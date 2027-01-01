use super::*;

async fn checkup(w: &World) -> Value {
    w.get(&format!("/api/v1/networks/{NETWORK}/checkup")).await
}
fn codes(checkup: &Value) -> Vec<String> {
    let findings = checkup["findings"].as_array().unwrap();
    let codes = findings.iter().map(|f| f["code"].as_str().unwrap());
    codes.map(String::from).collect()
}
fn found<'a>(checkup: &'a Value, code: &str) -> Vec<&'a Value> {
    let findings = checkup["findings"].as_array().unwrap();
    findings.iter().filter(|f| f["code"] == code).collect()
}
fn listed(finding: &Value) -> Vec<String> {
    let resources = finding["resources"].as_array().unwrap();
    let ids = resources.iter().map(|r| r["id"].as_str().unwrap());
    ids.map(String::from).collect()
}
fn is_offline(resource: &&Value) -> bool {
    resource["availability"] == "offline"
}

#[tokio::test]
async fn checkup_turns_the_map_and_offline_devices_into_advice_without_radio_traffic() {
    let extra = ["--topology-mode", "missing-last"];
    let mut w = World::start_extra(false, 0, 12, 0, false, &extra).await;
    let resources = w.get("/api/v1/resources").await;
    let items = resources["items"].as_array().unwrap().clone();
    let id = |ieee: &str| -> String {
        let item = items.iter().find(|r| r["external_ids"]["ieee"] == ieee);
        item.unwrap()["id"].as_str().unwrap().to_owned()
    };
    let first = id("0x00124b0000000001");
    let (switch, component) = w.component().await;
    let restricted = w.grant("reader", &["read"], &[&switch]).await;
    // Silent mains devices time out after a minute; pings would keep them online.
    let config = std::fs::read_to_string(&w.config).unwrap();
    let availability = "[availability]\nactive_timeout_seconds = 60\nping = false\n";
    std::fs::write(&w.config, format!("{config}\n{availability}")).unwrap();
    // Availability time runs ten times faster (debug builds only): the minute passes in 6 s.
    w.env
        .push(("ZEESM_TEST_AVAILABILITY_SCALE".into(), "10".into()));
    w.restart().await;

    // Without a map, nothing needs attention and a scan is offered, not run.
    let before = checkup(&w).await;
    assert_eq!(before["network_id"], NETWORK, "{before}");
    assert_eq!(before["scope"], "network", "{before}");
    assert_eq!(before["devices"], 12, "{before}");
    assert_eq!(before["map_age_seconds"], Value::Null, "{before}");
    assert_eq!(codes(&before), ["all_good", "stale_or_missing_map"]);
    assert_eq!(before["findings"][1]["params"]["map"], "missing");
    assert_eq!(before["attention"], 0, "{before}");
    assert_eq!(before["tips"], 1, "{before}");
    assert!(before["checked_at"].is_string(), "{before}");
    let operations = w.get("/api/v1/operations?limit=250").await;
    let scans = operations["items"].as_array().unwrap();
    assert!(!scans.iter().any(|o| o["action"] == "network.map.scan"));

    let scan = execute(&w, "network", NETWORK, "network.map.scan", json!({})).await;
    assert_eq!(scan["status"], "succeeded", "{scan}");
    let mapped = checkup(&w).await;
    assert!(mapped["map_age_seconds"].as_u64().unwrap() < 60, "{mapped}");
    assert!(mapped["map_completed_at"].is_string(), "{mapped}");
    assert_eq!(codes(&mapped)[0], "all_good", "{mapped}");
    assert!(found(&mapped, "stale_or_missing_map").is_empty());
    assert!(found(&mapped, "few_routers").is_empty(), "{mapped}");
    // The emulated map has routers 1, 6 and 11. The first two each carry four end devices;
    // router 11's only child, the last device, was left out of the map.
    let mut routers = vec![];
    for parent in found(&mapped, "single_parent") {
        assert_eq!(parent["severity"], "tip", "{mapped}");
        assert_eq!(parent["params"]["count"], 4, "{mapped}");
        assert_eq!(listed(parent).len(), 4, "{mapped}");
        let router = parent["params"]["router"]["id"].as_str().unwrap();
        routers.push(router.to_owned());
    }
    routers.sort();
    let mut expected = vec![first.clone(), id("0x00124b0000000006")];
    expected.sort();
    assert_eq!(routers, expected, "{mapped}");
    let mut carried = found(&mapped, "single_parent")
        .into_iter()
        .find(|p| p["params"]["router"]["id"] == first.as_str())
        .map(listed)
        .unwrap();
    carried.sort();
    let mut children = (2..=5)
        .map(|n| id(format!("0x{:016x}", 0x00124b0000000000u64 + n).as_str()))
        .collect::<Vec<_>>();
    children.sort();
    assert_eq!(carried, children, "{mapped}");
    let missing = found(&mapped, "not_in_map");
    assert_eq!(missing.len(), 1, "{mapped}");
    assert_eq!(missing[0]["params"]["count"], 1, "{mapped}");
    assert_eq!(listed(missing[0]), [id("0x00124b000000000c")], "{mapped}");
    assert_eq!(mapped["attention"], 0, "{mapped}");
    assert_eq!(mapped["tips"], 3, "{mapped}");

    // Every silent mains device goes offline; then one answers a command.
    let mut offline = 0;
    for _ in 0..90 {
        let resources = w.get("/api/v1/resources").await;
        let items = resources["items"].as_array().unwrap();
        offline = items.iter().filter(is_offline).count();
        if offline == 12 {
            break;
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    assert_eq!(offline, 12);
    let on = json!({"on":true});
    let op = execute(&w, "component", &component, "switch.set", on).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let after = checkup(&w).await;
    let down = found(&after, "offline_now");
    assert_eq!(down.len(), 1, "{after}");
    assert_eq!(down[0]["severity"], "attention", "{after}");
    assert_eq!(down[0]["params"]["power"], "mains", "{after}");
    assert_eq!(down[0]["params"]["count"], 11, "{after}");
    let named = listed(down[0]);
    assert_eq!(named.len(), 10, "{after}");
    assert!(!named.contains(&switch), "{after}");
    assert!(!codes(&after).contains(&"all_good".to_owned()), "{after}");
    // Each device went offline once since the gateway started, which is not unstable.
    assert!(found(&after, "unstable_device").is_empty(), "{after}");
    assert_eq!(after["attention"], 1, "{after}");

    // A caller granted one device sees advice about that device only, without the map.
    let path = format!("{}/api/v1/networks/{NETWORK}/checkup", w.url);
    let request = w.client.get(&path).bearer_auth(&restricted);
    let scoped = request.send().await.unwrap();
    assert_eq!(scoped.status(), 200);
    let scoped: Value = scoped.json().await.unwrap();
    assert_eq!(scoped["scope"], "devices", "{scoped}");
    assert_eq!(scoped["devices"], 1, "{scoped}");
    assert_eq!(scoped["map_age_seconds"], Value::Null, "{scoped}");
    assert_eq!(scoped["map_completed_at"], Value::Null, "{scoped}");
    assert_eq!(codes(&scoped), ["all_good"], "{scoped}");
    let text = scoped.to_string();
    for item in &items {
        let other = item["id"].as_str().unwrap();
        assert!(other == switch || !text.contains(other), "{scoped}");
    }
    let unknown = format!("{}/api/v1/networks/{}/checkup", w.url, Uuid::new_v4());
    let request = w.client.get(&unknown).bearer_auth(&w.token);
    assert_eq!(request.send().await.unwrap().status(), 404);
}
