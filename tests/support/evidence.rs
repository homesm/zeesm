use super::*;

#[tokio::test]
async fn command_evidence_requires_decoded_target_observations_and_preserves_expectations() {
    for mode in [
        "normal",
        "none",
        "unrelated",
        "mismatch",
        "unknown",
        "invalid",
    ] {
        let mut w =
            World::start_extra(false, 0, 2, 0, false, &["--completion-report-mode", mode]).await;
        let (id, cid) = w.component().await;
        let result = execute(&w, "component", &cid, "switch.set", json!({"on":true})).await;
        assert_eq!(result["status"], "succeeded", "protocol result for {mode}");
        assert_eq!(
            result["state_expectations"],
            json!([{"path":format!("{cid}/on"),"expected_value":true}])
        );
        let observed = result["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "observed_state");
        if ["normal", "mismatch"].contains(&mode) {
            let evidence = observed.unwrap();
            assert_eq!(
                evidence["confirmation"],
                if mode == "normal" {
                    "matched"
                } else {
                    "conflicting"
                }
            );
            assert_eq!(evidence["observations"].as_array().unwrap().len(), 1);
            assert_eq!(evidence["observations"][0]["path"], format!("{cid}/on"));
            assert_eq!(
                evidence["observations"][0]["matches_requested"],
                mode == "normal"
            );
        } else {
            assert!(
                observed.is_none(),
                "unrelated/invalid/unknown report confirmed {mode}"
            );
        }
        let state = w.get(&format!("/api/v1/resources/{id}/state")).await;
        let value = &state["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["path"] == format!("{cid}/on"))
            .unwrap()["observation"];
        if mode == "unknown" {
            assert_eq!(value["quality"], "unknown");
            assert!(value["value"].is_null());
        } else {
            assert_eq!(value["value"], mode == "normal");
        }
        w.restart().await;
        let loaded = w
            .get(&format!(
                "/api/v1/operations/{}",
                result["operation_id"].as_str().unwrap()
            ))
            .await;
        assert_eq!(loaded["state_expectations"], result["state_expectations"]);
        assert_eq!(loaded["evidence"], result["evidence"]);
    }
}

#[tokio::test]
async fn command_evidence_scopes_level_group_scene_and_reads_to_their_properties() {
    let w = World::start_extra(false, 0, 3, 0, false, &["--standard-capabilities"]).await;
    let page = w.get("/api/v1/resources").await;
    let r = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["components"].as_array().unwrap().len() == 7)
        .unwrap();
    let component = |key: &str| {
        r["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["key"] == key)
            .unwrap()["id"]
            .as_str()
            .unwrap()
    };
    let evidence = |op: &Value| {
        op["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "observed_state")
            .unwrap()
            .clone()
    };
    let level = execute(
        &w,
        "component",
        component("level"),
        "level.set",
        json!({"level":173,"with_on_off":true}),
    )
    .await;
    assert_eq!(level["state_expectations"].as_array().unwrap().len(), 2);
    assert_eq!(evidence(&level)["confirmation"], "matched");
    assert_eq!(
        evidence(&level)["observations"].as_array().unwrap().len(),
        2
    );
    let read = execute(
        &w,
        "component",
        component("temperature"),
        "device.read",
        json!({}),
    )
    .await;
    assert_eq!(evidence(&read)["confirmation"], "observed");
    assert_eq!(evidence(&read)["observations"].as_array().unwrap().len(), 1);
    assert!(
        read["state_expectations"][0]
            .get("expected_value")
            .is_none()
    );
    let second = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["profile_id"] == "standard.on_off")
        .unwrap()["components"][0]["id"]
        .as_str()
        .unwrap();
    let group=execute(&w,"network",NETWORK,"group.create",json!({"name":"Evidence group","zigbee_group_id":58,"members":[component("output"),second]})).await;
    let set = execute(
        &w,
        "group",
        group["result"]["group_id"].as_str().unwrap(),
        "group.switch.set",
        json!({"on":false}),
    )
    .await;
    assert_eq!(evidence(&set)["confirmation"], "matched");
    assert_eq!(set["state_expectations"].as_array().unwrap().len(), 2);
    let scene=execute(&w,"network",NETWORK,"scene.store",json!({"name":"Evidence scene","execution":"host","values":[{"component_id":component("output"),"values":{"on":true}},{"component_id":second,"values":{"on":false}}]})).await;
    let recall = execute(
        &w,
        "scene",
        scene["result"]["scene_id"].as_str().unwrap(),
        "scene.recall",
        json!({}),
    )
    .await;
    assert_eq!(evidence(&recall)["confirmation"], "matched");
    assert_eq!(recall["state_expectations"].as_array().unwrap().len(), 2);
}

/// `confirm_within_ms` keeps an acknowledged command open until the device's later report
/// confirms it, or until its time is up; without it the acknowledgement ends the command as
/// before. Out-of-range waits and targets that are no command are refused.
#[tokio::test]
async fn a_command_waits_for_the_devices_report_after_its_acknowledgement_when_asked() {
    let observed = |op: &Value| {
        op["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "observed_state")
            .cloned()
    };
    let w = World::start_extra(false, 0, 2, 0, false, &["--completion-report-mode", "late"]).await;
    let (_, cid) = w.component().await;
    let plain = execute(&w, "component", &cid, "switch.set", json!({"on":true})).await;
    assert_eq!(plain["status"], "succeeded", "{plain}");
    assert_eq!(observed(&plain), None, "{plain}");
    let mut body = request("component", &cid, "switch.set", json!({"on":false}));
    body["confirm_within_ms"] = json!(5000);
    let response = w.submit_settled(&body).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let accepted: Value = response.json().await.unwrap();
    let id = accepted["operation_id"].as_str().unwrap().to_owned();
    let op = w.complete(&id).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert!(op.get("progress").is_none(), "{op}");
    let evidence = observed(&op).unwrap_or_else(|| panic!("no report confirmed it: {op}"));
    assert_eq!(evidence["confirmation"], "matched", "{op}");
    assert_eq!(evidence["observations"][0]["path"], format!("{cid}/on"));
    assert_eq!(evidence["observations"][0]["value"], false);
    // Refused: no wait, a wait over two minutes, and a target that is no command's.
    for (wait, kind, target) in [
        (json!(0), "component", cid.clone()),
        (json!(120_001), "component", cid.clone()),
        (json!(1000), "network", NETWORK.to_owned()),
    ] {
        let mut body = request(kind, &target, "switch.set", json!({"on":true}));
        if kind == "network" {
            body = request(kind, &target, "network.permit_join", json!({"seconds":0}));
        }
        body["confirm_within_ms"] = wait.clone();
        let response = w.submit_settled(&body).await;
        assert_eq!(response.status(), 422, "{wait} {kind}");
    }
    drop(w);
    // A device that never reports: the wait ends at its time, and the command succeeds on its
    // acknowledgement as it would have without the wait.
    let w = World::start_extra(false, 0, 2, 0, false, &["--completion-report-mode", "none"]).await;
    let (_, cid) = w.component().await;
    let mut body = request("component", &cid, "switch.set", json!({"on":true}));
    body["confirm_within_ms"] = json!(1000);
    let started = std::time::Instant::now();
    let response = w.submit_settled(&body).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let accepted: Value = response.json().await.unwrap();
    let id = accepted["operation_id"].as_str().unwrap().to_owned();
    // Once acknowledged, it waits: running, at the stage `confirming`.
    let answered = |op: &Value| {
        op["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "protocol_response")
    };
    let mut waiting = w.get(&format!("/api/v1/operations/{id}")).await;
    while !answered(&waiting) && started.elapsed() < Wait::from_millis(900) {
        tokio::time::sleep(Wait::from_millis(60)).await;
        waiting = w.get(&format!("/api/v1/operations/{id}")).await;
    }
    assert_eq!(
        (&waiting["status"], &waiting["progress"]["stage"]),
        (&json!("running"), &json!("confirming")),
        "{waiting}"
    );
    let op = w.complete(&id).await;
    assert!(started.elapsed() >= Wait::from_millis(1000), "{op}");
    assert_eq!(op["status"], "succeeded", "{op}");
    assert!(op.get("progress").is_none(), "{op}");
    assert_eq!(observed(&op), None, "{op}");
}

/// `device.refresh` reads every endpoint of one device, with the reports as its evidence, and
/// is refused for that device again within 10 s; nothing reads by itself.
#[tokio::test]
async fn a_refresh_reads_the_device_and_waits_ten_seconds_before_another() {
    let w = World::start_extra(false, 0, 2, 0, false, &[]).await;
    let (id, _) = w.component().await;
    let operations = w.get("/api/v1/operations?limit=250").await;
    assert!(
        !operations["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["action"] == "device.refresh"),
        "{operations}"
    );
    let refreshed = execute(&w, "resource", &id, "device.refresh", json!({})).await;
    assert_eq!(refreshed["status"], "succeeded", "{refreshed}");
    let observed = refreshed["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "observed_state")
        .cloned()
        .unwrap_or_else(|| panic!("no reports came: {refreshed}"));
    assert_eq!(observed["confirmation"], "observed", "{observed}");
    let again = w
        .submit(&request("resource", &id, "device.refresh", json!({})))
        .await;
    assert_eq!(again.status(), 429);
    let refused: Value = again.json().await.unwrap();
    assert_eq!(refused["code"], "rate_limited", "{refused}");
}
