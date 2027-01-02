use super::*;

const FIRST: &str = "0x00124b0000000001";

fn traffic_path() -> String {
    format!("/api/v1/networks/{NETWORK}/traffic")
}
/// Switch the network's traffic statistics with `network.settings.set`, which must succeed.
async fn switch(w: &World, on: bool) {
    let arguments = json!({"traffic_statistics":on});
    let mut body = request("network", NETWORK, "network.settings.set", arguments);
    body["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    body["timeout_ms"] = json!(30000);
    let response = w.submit_settled(&body).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let receipt: Value = response.json().await.unwrap();
    let op = w.complete(receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
}
fn device<'a>(traffic: &'a Value, id: &str) -> &'a Value {
    let devices = traffic["devices"].as_array().unwrap();
    let found = devices.iter().find(|d| d["id"] == id);
    found.unwrap_or_else(|| panic!("{id} not counted: {traffic}"))
}
fn codes(traffic: &Value) -> Vec<String> {
    let findings = traffic["findings"].as_array().unwrap();
    let codes = findings.iter().map(|f| f["code"].as_str().unwrap());
    codes.map(String::from).collect()
}
/// Wait until the device's message count reaches `count`; the emulator reads its attribute
/// file every 200 ms.
async fn counted(w: &World, id: &str, count: u64) -> Value {
    for _ in 0..50 {
        let traffic = w.get(&traffic_path()).await;
        let devices = traffic["devices"].as_array().unwrap();
        let messages = devices
            .iter()
            .find(|d| d["id"] == id)
            .and_then(|d| d["messages"].as_u64());
        if messages == Some(count) {
            return traffic;
        }
        assert!(messages.is_none_or(|m| m < count), "{traffic}");
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("{id} did not reach {count} messages");
}

#[tokio::test]
async fn traffic_statistics_count_only_while_switched_on_and_drop_their_table_when_off() {
    let files = tempfile::tempdir().unwrap();
    let undelivered = files.path().join("undelivered");
    let attributes = files.path().join("attributes.json");
    let extra = [
        "--undelivered-file",
        undelivered.to_str().unwrap(),
        "--attribute-file",
        attributes.to_str().unwrap(),
    ];
    let mut w = World::start_extra(false, 0, 3, 0, false, &extra).await;
    let resources = w.get("/api/v1/resources").await;
    let items = resources["items"].as_array().unwrap().clone();
    let first = items.iter().find(|r| r["external_ids"]["ieee"] == FIRST);
    let first = first.unwrap()["id"].as_str().unwrap().to_owned();
    let (switch_id, component) = w.component().await;
    let other = items
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .find(|id| *id != first && *id != switch_id)
        .unwrap()
        .to_owned();
    // Availability pings would send commands of their own to the failing device.
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        format!("{config}\n[availability]\nping = false\n"),
    )
    .unwrap();
    let reader = w.grant("reader", &["read"], &[&other]).await;
    let contract = super::api_contract_tests::Contract::load(&w).await;

    // Off by default: no table and no memory; the settings record states the cost per device.
    let off = w.get(&traffic_path()).await;
    assert_eq!(off["enabled"], false, "{off}");
    assert_eq!(off["memory_bytes"], 0, "{off}");
    assert_eq!(off["bytes_per_device"], 112, "{off}");
    assert_eq!(off["totals"], Value::Null, "{off}");
    assert_eq!(off["devices"], json!([]), "{off}");
    let settings = w.get(&format!("/api/v1/networks/{NETWORK}/settings")).await;
    let option = &settings["options"]["traffic_statistics"];
    assert_eq!(
        (&option["value"], &option["default"], &option["applies"]),
        (&json!(false), &json!(false), &json!("live")),
        "{settings}"
    );
    assert_eq!(option["bytes_per_device"], 112, "{settings}");

    // Switched on live: the network keeps running and the file records the choice.
    switch(&w, true).await;
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["state"], "ready", "{network}");
    let saved = std::fs::read_to_string(&w.config).unwrap();
    assert!(saved.contains("traffic_statistics = true"), "{saved}");
    let on = w.get(&traffic_path()).await;
    assert_eq!(on["enabled"], true, "{on}");
    assert_eq!(on["scope"], "network", "{on}");
    assert!(on["since"].is_string(), "{on}");
    let memory = on["memory_bytes"].as_u64().unwrap();
    // One 112-byte entry for each of the network's three devices.
    assert_eq!(memory, 3 * 112, "{on}");
    assert_eq!(codes(&on), ["all_quiet", "short_window"], "{on}");

    // The first device reports the same temperature three times, then another value.
    let entry = |value: u32, padding: usize| {
        let entry = json!([{"endpoint":1,"cluster":1026,"attribute":0,"value":value}]);
        format!("{entry}{}", " ".repeat(padding))
    };
    for (count, text) in [
        entry(2150, 0),
        entry(2150, 1),
        entry(2150, 2),
        entry(2151, 0),
    ]
    .into_iter()
    .enumerate()
    {
        std::fs::write(&attributes, text).unwrap();
        counted(&w, &first, count as u64 + 1).await;
    }
    let reported = w.get(&traffic_path()).await;
    let counters = device(&reported, &first);
    assert_eq!(counters["messages"], 4, "{reported}");
    assert_eq!(counters["repeats"], 2, "{reported}");
    // The emulated reception of the first device's frames.
    assert_eq!(counters["lqi_average"], 200.0, "{reported}");
    assert_eq!(counters["lqi_min"], 200, "{reported}");
    assert_eq!(
        counters["clusters"],
        json!([{"endpoint":1,"cluster":1026}]),
        "{reported}"
    );
    assert_eq!(reported["totals"]["repeats"], 2, "{reported}");
    contract.named("NetworkTraffic", &reported);

    // Commands to a device without a route fail, and count by that cause.
    let switch_ieee =
        w.get(&format!("/api/v1/resources/{switch_id}")).await["external_ids"]["ieee"]
            .as_str()
            .unwrap()
            .to_owned();
    std::fs::write(&undelivered, format!("{switch_ieee} no_route\n")).unwrap();
    for _ in 0..3 {
        let op = execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true}),
        )
        .await;
        assert_eq!(op["status"], "failed", "{op}");
    }
    let failed = w.get(&traffic_path()).await;
    assert_eq!(
        device(&failed, &switch_id)["failures"]["no_route"],
        3,
        "{failed}"
    );
    assert_eq!(failed["totals"]["failures"]["no_route"], 3, "{failed}");
    assert_eq!(failed["totals"]["failures"]["no_ack"], 0, "{failed}");
    let findings = failed["findings"].as_array().unwrap();
    let route = findings.iter().find(|f| f["code"] == "route_requests");
    let route = route.unwrap_or_else(|| panic!("{failed}"));
    assert_eq!(route["severity"], "attention", "{failed}");
    assert_eq!(route["params"]["failures"], 3, "{failed}");
    assert_eq!(route["resources"][0]["id"], switch_id.as_str(), "{failed}");
    contract.named("NetworkTraffic", &failed);
    std::fs::remove_file(&undelivered).unwrap();

    // A caller granted one device sees that device only, without network-wide figures.
    let scoped = w.client.get(format!("{}{}", w.url, traffic_path()));
    let scoped: Value = scoped
        .bearer_auth(&reader)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(scoped["scope"], "devices", "{scoped}");
    assert_eq!(scoped["routers"], Value::Null, "{scoped}");
    assert_eq!(scoped["totals"]["link_lost"], Value::Null, "{scoped}");
    assert_eq!(scoped["totals"]["failures"]["no_route"], 0, "{scoped}");
    let text = scoped.to_string();
    assert!(
        !text.contains(&first) && !text.contains(&switch_id),
        "{scoped}"
    );
    contract.named("NetworkTraffic", &scoped);
    contract.finish();

    // A restart starts a fresh window while the setting stays on.
    w.restart().await;
    let fresh = w.get(&traffic_path()).await;
    assert_eq!(fresh["enabled"], true, "{fresh}");
    assert_ne!(fresh["since"], failed["since"], "{fresh}");
    assert_eq!(fresh["totals"]["failures"]["no_route"], 0, "{fresh}");

    // Switched off, the table is gone and the file is as it was.
    switch(&w, false).await;
    let gone = w.get(&traffic_path()).await;
    assert_eq!(gone["enabled"], false, "{gone}");
    assert_eq!(gone["memory_bytes"], 0, "{gone}");
    assert_eq!(gone["devices"], json!([]), "{gone}");
    let saved = std::fs::read_to_string(&w.config).unwrap();
    assert!(!saved.contains("traffic_statistics"), "{saved}");
    let unknown = format!("{}/api/v1/networks/{}/traffic", w.url, Uuid::new_v4());
    let request = w.client.get(&unknown).bearer_auth(&w.token);
    assert_eq!(request.send().await.unwrap().status(), 404);
}
