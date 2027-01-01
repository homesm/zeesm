//! Direct control ("works without the hub") through the shared group and binding operations:
//! candidate filtering, a remote bound to a new group and to one light, a sleeping remote's
//! failure and safe retry, and stopping direct control again.
use super::*;

async fn view(w: &World, id: &str) -> Value {
    w.get(&format!("/api/v1/resources/{id}/direct-control"))
        .await
}
fn resource_id(resources: &Value, model: &str) -> String {
    resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["model"] == model)
        .unwrap_or_else(|| panic!("no {model}: {resources}"))["id"]
        .as_str()
        .unwrap()
        .to_owned()
}
fn target(control: &Value, resource: &str) -> Value {
    control["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["resource_id"] == resource)
        .unwrap_or_else(|| panic!("{resource} is not offered: {control}"))
        .clone()
}

#[tokio::test]
async fn direct_control_offers_matching_lights_binds_a_group_and_one_light_and_stops_again() {
    let mut w = World::start_extra(false, 0, 5, 0, false, &["--remote"]).await;
    let resources = w.get("/api/v1/resources").await;
    let remote = resource_id(&resources, "Emulated dimmer remote");
    let dimmable = resource_id(&resources, "Emulated switch 3");
    let plain = resource_id(&resources, "Emulated switch 5");

    // Candidates: only the remote sends On/Off; only lights accept it, each with the
    // clusters both sides support. Color and OTA client clusters find no matching light.
    let listed = w.get("/api/v1/direct-control").await;
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{listed}");
    assert_eq!(items[0]["resource_id"], remote.as_str());
    let v = view(&w, &remote).await;
    assert_eq!(v["may_sleep"], true);
    let control = v["controls"][0].clone();
    assert_eq!(v["controls"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(control["clusters"], json!([6, 8, 768]));
    assert_eq!(control["targets"].as_array().unwrap().len(), 2, "{v}");
    assert_eq!(target(&control, &dimmable)["clusters"], json!([6, 8]));
    assert_eq!(target(&control, &plain)["clusters"], json!([6]));
    assert!(control["links"].as_array().unwrap().is_empty());
    assert!(
        view(&w, &dimmable).await["controls"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let source = control["component_id"].as_str().unwrap().to_owned();
    let lamp = target(&control, &dimmable)["component_id"].clone();
    let plug = target(&control, &plain)["component_id"].clone();
    let free = v["free_group_id"].as_u64().unwrap();

    // Only a controller endpoint can own a direct-control group.
    let wrong = w
        .submit(&request(
            "network",
            NETWORK,
            "group.create",
            json!({"name":"Wrong","members":[lamp,plug],"controller":lamp}),
        ))
        .await;
    assert_eq!(wrong.status(), 422);

    // Several lights: a new group made for this remote, then each supported cluster bound.
    let created = execute(
        &w,
        "network",
        NETWORK,
        "group.create",
        json!({"name":"Remote: Emulated dimmer remote","members":[lamp,plug],"controller":source}),
    )
    .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    // The gateway's allocator chose the number the view offered.
    assert_eq!(created["result"]["zigbee_group_id"], free);
    let group = created["result"]["group_id"].as_str().unwrap().to_owned();
    assert_eq!(
        w.get(&format!("/api/v1/groups/{group}")).await["controller"],
        source.as_str()
    );
    let to_group = json!({"kind":"group","id":group});
    let mut group_bindings = vec![];
    for cluster in [6, 8] {
        let op = execute(
            &w,
            "network",
            NETWORK,
            "binding.set",
            json!({"source":source,"cluster":cluster,"destination":to_group}),
        )
        .await;
        assert_eq!(op["status"], "succeeded", "{op}");
        group_bindings.push(op["result"]["binding_id"].clone());
    }
    let v = view(&w, &remote).await;
    let links = v["controls"][0]["links"].as_array().unwrap();
    assert_eq!(links.len(), 1, "{v}");
    assert_eq!(links[0]["destination"], to_group);
    assert_eq!(links[0]["state"], "confirmed");
    assert_eq!(links[0]["group_removable"], true);
    assert_eq!(links[0]["group"]["created_for_this_control"], true);
    assert_eq!(
        links[0]["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| (b["cluster"].clone(), b["state"].clone()))
            .collect::<Vec<_>>(),
        [
            (json!(6), json!("confirmed")),
            (json!(8), json!("confirmed")),
        ]
    );
    assert_eq!(links[0]["lights"].as_array().unwrap().len(), 2);
    for light in [&dimmable, &plain] {
        let by = view(&w, light).await["controlled_by"].clone();
        assert_eq!(by.as_array().unwrap().len(), 1, "{by}");
        assert_eq!(by[0]["controller"]["resource_id"], remote.as_str());
        assert_eq!(by[0]["state"], "confirmed");
    }
    // A retry of the same setup finds the group to reuse and the same binding record.
    assert!(
        v["controls"][0]["groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["id"] == group.as_str())
    );
    let again = execute(
        &w,
        "network",
        NETWORK,
        "binding.set",
        json!({"source":source,"cluster":6,"destination":to_group}),
    )
    .await;
    assert_eq!(again["status"], "succeeded");
    assert_eq!(again["result"]["binding_id"], group_bindings[0]);
    // The group stays while its bindings use it.
    assert_eq!(
        w.submit(&request("group", &group, "group.remove", json!({})))
            .await
            .status(),
        409
    );

    // One light: bound directly to its component, no group.
    let to_lamp = json!({"kind":"component","id":lamp});
    for cluster in [6, 8] {
        let op = execute(
            &w,
            "network",
            NETWORK,
            "binding.set",
            json!({"source":source,"cluster":cluster,"destination":to_lamp}),
        )
        .await;
        assert_eq!(op["status"], "succeeded", "{op}");
    }
    let v = view(&w, &remote).await;
    let direct = v["controls"][0]["links"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["destination"] == to_lamp)
        .unwrap_or_else(|| panic!("no direct link: {v}"))
        .clone();
    assert!(direct["group"].is_null());
    assert_eq!(direct["state"], "confirmed");
    assert_eq!(
        view(&w, &dimmable).await["controlled_by"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // A group that setup did not make is never removed with direct control.
    let kitchen = execute(
        &w,
        "network",
        NETWORK,
        "group.create",
        json!({"name":"Kitchen","members":[plug]}),
    )
    .await;
    assert_eq!(kitchen["status"], "succeeded", "{kitchen}");
    let kitchen = kitchen["result"]["group_id"].as_str().unwrap().to_owned();
    let to_kitchen = json!({"kind":"group","id":kitchen});
    let op = execute(
        &w,
        "network",
        NETWORK,
        "binding.set",
        json!({"source":source,"cluster":6,"destination":to_kitchen}),
    )
    .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let v = view(&w, &remote).await;
    let shared = v["controls"][0]["links"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["destination"] == to_kitchen)
        .unwrap()
        .clone();
    assert_eq!(shared["group_removable"], false);

    // Stop controlling directly: remove every direct binding, then only the group made for
    // this remote.
    for link in v["controls"][0]["links"].as_array().unwrap() {
        for b in link["bindings"].as_array().unwrap() {
            let op = execute(
                &w,
                "binding",
                b["id"].as_str().unwrap(),
                "binding.remove",
                json!({}),
            )
            .await;
            assert_eq!(op["status"], "succeeded", "{op}");
        }
    }
    let removed = execute(&w, "group", &group, "group.remove", json!({})).await;
    assert_eq!(removed["status"], "succeeded", "{removed}");
    let v = view(&w, &remote).await;
    assert!(
        v["controls"][0]["links"].as_array().unwrap().is_empty(),
        "{v}"
    );
    for light in [&dimmable, &plain] {
        assert!(
            view(&w, light).await["controlled_by"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
    let groups = w.get("/api/v1/groups").await;
    let groups = groups["items"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!(groups[0]["id"], kitchen.as_str());

    // A principal sees only lights inside its grants.
    let restricted = w.grant("remote-only", &["read"], &[remote.as_str()]).await;
    let hidden: Value = w
        .client
        .get(format!(
            "{}/api/v1/resources/{remote}/direct-control",
            w.url
        ))
        .bearer_auth(&restricted)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        hidden["controls"][0]["targets"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{hidden}"
    );
    let denied = w
        .client
        .get(format!("{}/api/v1/resources/{plain}/direct-control", w.url))
        .bearer_auth(&restricted)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
}

#[tokio::test]
async fn direct_control_reports_a_sleeping_remote_and_a_retry_confirms_the_same_binding() {
    let w = World::start_extra(
        false,
        0,
        5,
        0,
        false,
        &["--remote", "--asleep-binding-requests", "1"],
    )
    .await;
    let resources = w.get("/api/v1/resources").await;
    let remote = resource_id(&resources, "Emulated dimmer remote");
    let plain = resource_id(&resources, "Emulated switch 5");
    let control = view(&w, &remote).await["controls"][0].clone();
    let source = control["component_id"].clone();
    let light = target(&control, &plain)["component_id"].clone();
    let arguments =
        json!({"source":source,"cluster":6,"destination":{"kind":"component","id":light}});
    let failed = execute(&w, "network", NETWORK, "binding.set", arguments.clone()).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    assert!(
        failed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("awake"),
        "{failed}"
    );
    // The failure is recorded as requested-but-failed, never as working direct control.
    let v = view(&w, &remote).await;
    let link = v["controls"][0]["links"][0].clone();
    assert_eq!(link["state"], "failed", "{v}");
    assert_eq!(link["bindings"][0]["state"], "failed");
    assert_eq!(
        view(&w, &plain).await["controlled_by"][0]["state"],
        "failed"
    );
    // After a button press the same request completes on the same binding record.
    let retried = execute(&w, "network", NETWORK, "binding.set", arguments).await;
    assert_eq!(retried["status"], "succeeded", "{retried}");
    assert_eq!(retried["result"]["binding_id"], link["bindings"][0]["id"]);
    let v = view(&w, &remote).await;
    assert_eq!(v["controls"][0]["links"][0]["state"], "confirmed", "{v}");
    assert_eq!(
        w.get("/api/v1/bindings").await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}
