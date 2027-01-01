use super::*;

fn audit_lines(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}
fn ends_with(lines: &[String], tail: &[&str]) -> bool {
    lines.len() >= tail.len() && lines[lines.len() - tail.len()..] == *tail
}
async fn pair(w: &World, arguments: Value) -> Value {
    w.execute("network", NETWORK, "network.permit_join", arguments)
        .await
}

#[tokio::test]
async fn native_pairing_opens_the_whole_network_or_one_router_and_closes_everywhere() {
    let temp = tempfile::tempdir().unwrap();
    let audit = temp.path().join("pairing-audit");
    let mut extra = vec!["--pairing-audit", audit.to_str().unwrap()];
    extra.extend(ROUTER_PAIRING);
    let w = World::start_extra(false, &extra).await;
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["capabilities"]["permit_join_scope"], "network");
    assert_eq!(network["capabilities"]["permit_join_via_router"], true);
    assert!(network["permit_join_scope"].is_null() && network["permit_join_via"].is_null());

    // Network-wide: the coordinator's own window, then a broadcast to every router.
    let open = pair(&w, json!({"seconds":60})).await;
    assert_eq!(open["status"], "succeeded", "{open}");
    assert_eq!(open["result"]["scope"], "network");
    assert!(open["result"]["permit_join_until"].is_string());
    assert!(open["result"].get("via").is_none());
    assert!(ends_with(
        &audit_lines(&audit),
        &["pairing 60", "broadcast 60"]
    ));
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["permit_join_scope"], "network");
    assert!(network["permit_join_via"].is_null());

    // Through one router: the open window closes everywhere first, the coordinator stays
    // closed, and only the router opens; it answers the unicast request.
    let resources = w.get("/api/v1/resources").await;
    let router = resources["items"][0]["id"].as_str().unwrap().to_owned();
    let through = pair(&w, json!({"seconds":90,"via":router})).await;
    assert_eq!(through["status"], "succeeded", "{through}");
    assert_eq!(through["result"]["scope"], "router");
    assert_eq!(through["result"]["via"], router);
    let lines = audit_lines(&audit);
    assert!(
        ends_with(&lines, &["broadcast 0", "pairing 0", "router 1234 90"]),
        "{lines:?}"
    );
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["permit_join_scope"], "router");
    assert_eq!(network["permit_join_via"], router);

    // Closing always closes the coordinator and every router.
    let close = pair(&w, json!({"seconds":0,"via":router})).await;
    assert_eq!(close["status"], "succeeded", "{close}");
    assert_eq!(close["result"]["scope"], "network");
    assert!(close["result"]["permit_join_until"].is_null());
    assert!(ends_with(
        &audit_lines(&audit),
        &["pairing 0", "broadcast 0"]
    ));
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert!(network["permit_join_until"].is_null());
    assert!(network["permit_join_scope"].is_null() && network["permit_join_via"].is_null());

    // Coordinator only, from a closed network: no broadcast.
    let before = audit_lines(&audit).len();
    let coordinator = pair(&w, json!({"seconds":30,"via":"coordinator"})).await;
    assert_eq!(coordinator["status"], "succeeded", "{coordinator}");
    assert_eq!(coordinator["result"]["scope"], "coordinator");
    let lines = audit_lines(&audit);
    assert!(ends_with(&lines, &["pairing 30"]), "{lines:?}");
    assert!(lines[before..].iter().all(|l| !l.starts_with("broadcast")));

    // An unknown device is refused before any radio traffic.
    let before = audit_lines(&audit).len();
    let unknown = request(
        "network",
        NETWORK,
        "network.permit_join",
        json!({"seconds":60,"via":Uuid::new_v4()}),
    );
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&unknown)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 422);
    assert_eq!(audit_lines(&audit).len(), before);
}

async fn submitted(w: &World, arguments: Value) -> reqwest::Response {
    let body = request("network", NETWORK, "network.permit_join", arguments);
    w.client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&body)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn native_pairing_with_an_install_code_gives_the_trust_center_that_device_key_first() {
    let temp = tempfile::tempdir().unwrap();
    let audit = temp.path().join("pairing-audit");
    let mut extra = vec!["--pairing-audit", audit.to_str().unwrap()];
    extra.extend(ROUTER_PAIRING);
    let w = World::start_extra(false, &extra).await;
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    let support = &network["capabilities"]["install_codes"];
    let label = "Z:00124B00AABBCCDD$I:83FED3407A939723A5C639B26916D505C3B5";
    let pairing = json!({"seconds":60,"install_code":{"code":label}});
    let before = audit_lines(&audit).len();
    let Some((line, short_codes)) = INSTALL_CODES else {
        // Without support admission refuses before any radio traffic.
        assert!(support.is_null(), "{support}");
        let response = submitted(&w, pairing).await;
        assert_eq!(response.status(), 422);
        let error: Value = response.json().await.unwrap();
        assert_eq!(error["code"], "unsupported_action");
        assert_eq!(audit_lines(&audit).len(), before);
        return;
    };
    assert_eq!(support["short_codes"], short_codes);

    // The device's key reaches the radio before the window opens.
    let open = pair(&w, pairing).await;
    assert_eq!(open["status"], "succeeded", "{open}");
    let named = json!({"ieee":"0x00124b00aabbccdd"});
    assert_eq!(open["result"]["install_code"], named);
    let lines = audit_lines(&audit)[before..].to_vec();
    let key = lines.iter().position(|l| l == line);
    let window = lines.iter().position(|l| l == "pairing 60");
    let ordered = key.is_some() && window.is_some() && key < window;
    assert!(ordered, "{lines:?}");
    assert!(ends_with(&lines, &["broadcast 60"]), "{lines:?}");

    // A wrong CRC never reaches the radio; neither does a short code where the firmware
    // takes only 16-byte ones.
    let before = audit_lines(&audit).len();
    let ieee = "00124b00aabbccdd";
    let wrong = "83FED3407A939723A5C639B26916D505C3B4";
    let refused = json!({"seconds":60,"install_code":{"code":wrong,"ieee":ieee}});
    assert_eq!(submitted(&w, refused).await.status(), 422);
    assert_eq!(audit_lines(&audit).len(), before);
    let short = json!({"seconds":60,"install_code":{"code":"1122334455665A60","ieee":ieee}});
    if short_codes {
        let open = pair(&w, short).await;
        assert_eq!(open["status"], "succeeded", "{open}");
    } else {
        let response = submitted(&w, short).await;
        assert_eq!(response.status(), 422);
        assert_eq!(audit_lines(&audit).len(), before);
    }
    let close = pair(&w, json!({"seconds":0})).await;
    assert_eq!(close["status"], "succeeded", "{close}");
}
