async fn first_resource(w: &World, wanted: &str) -> Value {
    for _ in 0..300 {
        if let Ok(response) = w
            .client
            .get(format!("{}/api/v1/resources", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            && let Ok(page) = response.json::<Value>().await
            && page["items"][0]["interview"] == wanted
        {
            return page["items"][0].clone();
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("device interview never became {wanted}");
}
async fn reinterview(w: &World, resource: &Value) -> Value {
    let mut body = request(
        "resource",
        resource["id"].as_str().unwrap(),
        "device.interview",
        json!({}),
    );
    body["expected_revision"] = resource["revision"].clone();
    body["timeout_ms"] = json!(10000);
    let accepted = w.submit(&body).await;
    w.complete(accepted["operation_id"].as_str().unwrap()).await
}

#[tokio::test]
async fn failed_join_interview_lists_the_device_and_reinterview_identifies_it() {
    let mut w = World::start_with(false, &["--drop-endpoint-requests", "1"], false).await;
    let joined = first_resource(&w, "failed").await;
    let id = joined["id"].as_str().unwrap().to_owned();
    assert_eq!(joined["components"], json!([]));
    assert_eq!(joined["name"], "Unidentified Zigbee device");
    assert_eq!(joined["manufacturer"], "Unknown");
    assert_eq!(joined["external_ids"]["ieee"], "0x00124b0000000001");
    // It joined, though its join interview failed: the gateway says when.
    assert!(joined["joined_at"].is_string(), "{joined}");
    let diagnostics = w
        .client
        .get(format!("{}/api/v1/resources/{id}/interview", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(diagnostics.status(), 404);
    let done = reinterview(&w, &joined).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(done["progress"]["stage"], "complete");
    let after = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(after["interview"], "complete");
    assert_ne!(after["model"], "Unidentified Zigbee device");
    assert_eq!(after["name"], after["model"]);
    assert!(after.get("custom_name").is_none(), "{after}");
    // Neither the driver's later join interview nor one someone asks for is another join.
    assert_eq!(after["joined_at"], joined["joined_at"], "{after}");
    assert!(after["components"].as_array().unwrap().len() >= 3, "{after}");
    let switch = component(&after, "ep2.output");
    assert_eq!(
        w.execute("component", switch, "switch.set", json!({"on": true}))
            .await["status"],
        "succeeded"
    );
    w.restart().await;
    let restarted = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(restarted["interview"], "complete");
    assert_eq!(restarted["name"], after["name"]);
    // A restart is no join.
    assert_eq!(restarted["joined_at"], joined["joined_at"], "{restarted}");
    assert_eq!(
        w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn incomplete_join_interview_is_flagged_and_reinterview_keeps_the_chosen_name() {
    let w = World::start_with(false, &["--drop-join-identity"], false).await;
    let joined = first_resource(&w, "incomplete").await;
    let id = joined["id"].as_str().unwrap().to_owned();
    assert_eq!(joined["model"], "Unidentified Zigbee device");
    assert_eq!(joined["manufacturer"], "Unknown");
    let mut rename = request(
        "resource",
        &id,
        "device.rename",
        json!({"name": "Garden sensor"}),
    );
    rename["expected_revision"] = joined["revision"].clone();
    let renamed = w.submit(&rename).await;
    assert_eq!(
        w.complete(renamed["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    let before = w.get(&format!("/api/v1/resources/{id}")).await;
    let done = reinterview(&w, &before).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    let after = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(after["interview"], "complete");
    assert_eq!(after["name"], "Garden sensor");
    assert_eq!(after["custom_name"], true);
    assert_ne!(after["manufacturer"], "Unknown");
    assert_ne!(after["model"], "Unidentified Zigbee device");
    let diagnostic = w.get(&format!("/api/v1/resources/{id}/interview")).await;
    assert_eq!(diagnostic["descriptor"]["firmware"], "1.2.3");
}

async fn run(w: &World, body: Value) -> Value {
    let accepted = w.submit(&body).await;
    w.complete(accepted["operation_id"].as_str().unwrap()).await
}
async fn changed(w: &World, id: &str, action: &str, arguments: Value) -> Value {
    let mut body = request("resource", id, action, arguments);
    body["expected_revision"] = w.get(&format!("/api/v1/resources/{id}")).await["revision"].clone();
    let accepted = w.submit(&body).await;
    w.complete(accepted["operation_id"].as_str().unwrap()).await
}

#[tokio::test]
async fn a_device_that_left_is_kept_and_comes_back_with_its_name_groups_and_settings() {
    let mut w = World::start_extra(false, &["--leave-indication"]).await;
    let device = w.get("/api/v1/resources").await["items"][0].clone();
    let id = device["id"].as_str().unwrap().to_owned();
    let output = component(&device, "ep2.output").to_owned();
    assert_eq!(
        changed(&w, &id, "device.rename", json!({"name": "Garden pump"})).await["status"],
        "succeeded"
    );
    let group = w
        .execute(
            "network",
            NETWORK,
            "group.create",
            json!({"name":"Garden","zigbee_group_id":77,"members":[output]}),
        )
        .await;
    assert_eq!(group["status"], "succeeded", "{group}");
    let gid = group["result"]["group_id"].as_str().unwrap().to_owned();
    let mut leave = request("resource", &id, "device.leave", json!({}));
    leave["expected_revision"] = w.get(&format!("/api/v1/resources/{id}")).await["revision"].clone();
    assert_eq!(run(&w, leave).await["status"], "succeeded");
    let mut left = Value::Null;
    for _ in 0..100 {
        left = w.get(&format!("/api/v1/resources/{id}")).await;
        if left["left_at"].is_string() {
            break;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    assert!(left["left_at"].is_string(), "{left}");
    assert_eq!(left["availability"], "unavailable");
    assert_eq!(left["name"], "Garden pump");
    let control = request("component", &output, "switch.set", json!({"on": true}));
    let refused = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&control)
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 503);
    // A new connection makes the emulated device announce itself again. It is back with
    // its name, groups and settings, without a decision to make.
    w.restart().await;
    let back = w.get(&format!("/api/v1/resources/{id}")).await;
    assert!(back.get("left_at").is_none(), "{back}");
    assert_eq!(back["availability"], "online");
    assert_eq!(back["name"], "Garden pump");
    assert_eq!(w.get("/api/v1/resources").await["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        w.get(&format!("/api/v1/groups/{gid}")).await["members"],
        json!([output])
    );
    assert_eq!(
        w.execute("component", &output, "switch.set", json!({"on": true}))
            .await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn reinterview_can_start_a_device_over_or_keep_what_people_chose() {
    for keep in [true, false] {
        let w = World::start(false).await;
        let device = w.get("/api/v1/resources").await["items"][0].clone();
        let id = device["id"].as_str().unwrap().to_owned();
        let output = component(&device, "ep2.output").to_owned();
        assert_eq!(
            changed(&w, &id, "device.rename", json!({"name": "Garden pump"})).await["status"],
            "succeeded"
        );
        let group = w
            .execute(
                "network",
                NETWORK,
                "group.create",
                json!({"name":"Garden","zigbee_group_id":78,"members":[output]}),
            )
            .await;
        let gid = group["result"]["group_id"].as_str().unwrap().to_owned();
        let mut body = request("resource", &id, "device.interview", json!({"keep": keep}));
        body["expected_revision"] =
            w.get(&format!("/api/v1/resources/{id}")).await["revision"].clone();
        body["timeout_ms"] = json!(10000);
        let accepted = w.submit(&body).await;
        let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
        assert_eq!(done["status"], "succeeded", "{done}");
        let after = w.get(&format!("/api/v1/resources/{id}")).await;
        let members = w.get(&format!("/api/v1/groups/{gid}")).await["members"].clone();
        if keep {
            assert_eq!(after["name"], "Garden pump");
            assert_eq!(members, json!([output]));
            assert!(done["result"].get("removed").is_none(), "{done}");
        } else {
            assert_eq!(after["name"], "ZNP two-channel relay");
            assert_eq!(members, json!([]));
            assert_eq!(
                done["result"]["removed"],
                json!([{"kind":"group","id":gid,"name":"Garden"}])
            );
        }
        assert_eq!(after["components"], device["components"]);
    }
}

#[tokio::test]
async fn a_router_that_lists_the_green_power_endpoint_is_interviewed_without_it() {
    // Z-Stack routers that act as Green Power proxies list endpoint 242 beside their
    // application endpoints; the interview recognizes it and keeps the device's endpoints.
    let w = World::start_with(false, &["--green-power-proxy"], false).await;
    let joined = first_resource(&w, "complete").await;
    let id = joined["id"].as_str().unwrap();
    let interview = w.get(&format!("/api/v1/resources/{id}/interview")).await;
    let endpoints: Vec<u64> = interview["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_u64().unwrap())
        .collect();
    assert_eq!(endpoints, [1, 2], "{interview}");
    assert!(joined["components"].as_array().unwrap().len() >= 3, "{joined}");
}
