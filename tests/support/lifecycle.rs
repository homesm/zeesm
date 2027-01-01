use super::*;

pub(super) async fn finish_slow(w: &World, id: &str) -> Value {
    for _ in 0..50 {
        let op = w.get(&format!("/api/v1/operations/{id}")).await;
        if !["queued", "running"].contains(&op["status"].as_str().unwrap()) {
            return op;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("operation did not finish");
}

#[tokio::test]
async fn device_removal_commit_failure_preserves_inventory_and_queued_work_is_cancelled_atomically()
{
    let w = World::start_options(false, 800).await;
    let (id, cid) = w.component().await;
    let body = forget_request(&w, &id, false).await;
    let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER reject_removal BEFORE INSERT ON operations BEGIN SELECT RAISE(ABORT,'injected write failure'); END;").unwrap();
    assert_eq!(w.submit(&body).await.status(), 503);
    assert_eq!(w.get(&format!("/api/v1/resources/{id}")).await["id"], id);
    assert!(
        w.get("/api/v1/removed_devices").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    db.execute_batch("DROP TRIGGER reject_removal;").unwrap();
    // Occupy the radio with unrelated work so the target command remains queued.
    let barrier: Value = w
        .submit(&request("network", NETWORK, "diagnostics.scan", json!({})))
        .await
        .json()
        .await
        .unwrap();
    for _ in 0..100 {
        if w.get(&format!(
            "/api/v1/operations/{}",
            barrier["operation_id"].as_str().unwrap()
        ))
        .await["status"]
            == "running"
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(5)).await;
    }
    let queued: Value = w
        .submit(&request("component", &cid, "switch.toggle", json!({})))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(w.submit(&body).await.status(), 202);
    let op = w.complete(queued["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "cancelled");
    assert_eq!(op["error"]["code"], "device_removed");
    finish_slow(&w, barrier["operation_id"].as_str().unwrap()).await;
    let admitted: Value = w
        .submit(&request("network", NETWORK, "diagnostics.scan", json!({})))
        .await
        .json()
        .await
        .unwrap();
    let scan = finish_slow(&w, admitted["operation_id"].as_str().unwrap()).await;
    assert_eq!(scan["result"]["actuations"], 0);
}

/// Forgetting the device at its current revision.
pub(super) async fn forget_request(w: &World, id: &str, detach: bool) -> Value {
    let mut body = request("resource", id, "device.forget", json!({"detach":detach}));
    body["expected_revision"] = w.get(&format!("/api/v1/resources/{id}")).await["revision"].clone();
    body
}

#[tokio::test]
async fn device_removal_is_durable_scoped_and_restores_stable_identity_after_interview() {
    let mut w = World::start(false).await;
    let (id, cid) = w.component().await;
    let token = w
        .grant("device-manager", &["read", "network.manage"], &[&id])
        .await;
    let before = w.get(&format!("/api/v1/resources/{id}")).await;
    let body = forget_request(&w, &id, false).await;
    let r = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 202);
    let op: Value = r.json().await.unwrap();
    let oid = op["operation_id"].as_str().unwrap();
    assert_eq!(
        w.complete(oid).await["result"]["local_record_removed"],
        true
    );
    for _ in 0..2 {
        assert!(
            !w.get("/api/v1/resources").await["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == id)
        );
        assert_eq!(w.get("/api/v1/removed_devices").await["items"][0]["id"], id);
        let retry = w
            .client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(retry.status(), 202);
        assert_eq!(retry.json::<Value>().await.unwrap()["operation_id"], oid);
        let visible = w
            .client
            .get(format!("{}/api/v1/operations/{oid}", w.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(visible.status(), 200);
        w.restart().await;
    }
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=resource&target_id={id}"
        ))
        .await;
    assert_eq!(
        actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["action"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["device.restore_record", "device.replace"]
    );
    let old = w.get(&format!("/api/v1/removed_devices/{id}")).await;
    let mut restore = request("resource", &id, "device.restore_record", json!({}));
    restore["expected_revision"] = old["resource"]["revision"].clone();
    let response = w.submit(&restore).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let after = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(after["components"], before["components"]);
    assert_eq!(after["availability"], "unavailable");
    assert_eq!(
        w.submit(&request(
            "component",
            &cid,
            "switch.set",
            json!({"on":true})
        ))
        .await
        .status(),
        503
    );
    let mut interview = request("resource", &id, "device.interview", json!({}));
    interview["expected_revision"] = after["revision"].clone();
    let r = w.submit(&interview).await;
    assert_eq!(r.status(), 202);
    let accepted: Value = r.json().await.unwrap();
    assert_eq!(
        w.complete(accepted["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    assert_eq!(
        execute(&w, "component", &cid, "switch.set", json!({"on":true})).await["status"],
        "succeeded"
    );
    assert!(
        w.get("/api/v1/removed_devices").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

/// The group once no removal of it is pending any more.
pub(super) async fn settled_group(w: &World, id: &str) -> Value {
    for _ in 0..100 {
        let group = w.get(&format!("/api/v1/groups/{id}")).await;
        if group["pending_removals"]
            .as_array()
            .is_some_and(|p| p.is_empty())
            && group["status"] != "pending"
        {
            return group;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("the group's removal cleanup did not finish");
}

#[tokio::test]
async fn device_removal_cleans_a_reachable_device_and_refuses_an_undetached_removal() {
    let w = World::start(false).await;
    let (id, cid) = w.component().await;
    let g = execute(
        &w,
        "network",
        NETWORK,
        "group.create",
        json!({"name":"Cleanup","zigbee_group_id":82,"members":[cid]}),
    )
    .await;
    assert_eq!(g["status"], "succeeded");
    let gid = g["result"]["group_id"].as_str().unwrap();
    let s=execute(&w,"network",NETWORK,"scene.store",json!({"name":"Host scene","execution":"host","values":[{"component_id":cid,"values":{"on":true}}]})).await;
    assert_eq!(s["status"], "succeeded");
    let sid = s["result"]["scene_id"].as_str().unwrap();
    let body = forget_request(&w, &id, false).await;
    let response = w.submit(&body).await;
    assert_eq!(response.status(), 409);
    assert_eq!(
        response.json::<Value>().await.unwrap()["code"],
        "device_dependency_conflict"
    );
    let body = forget_request(&w, &id, true).await;
    let response = w.submit(&body).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let accepted: Value = response.json().await.unwrap();
    let forgotten = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(forgotten["result"]["cleanup"]["device_cleanup"], true);
    // The device still answered, so it is asked to leave the group at once.
    let group = settled_group(&w, gid).await;
    assert!(group["members"].as_array().unwrap().is_empty(), "{group}");
    assert!(group["confirmed_members"].as_array().unwrap().is_empty());
    assert_eq!(group["left_on_devices"], Value::Null, "{group}");
    assert_eq!(group["status"], "confirmed", "{group}");
    let cleanup = w.get("/api/v1/operations?limit=250").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["action"] == "group.members.set" && o["target"]["id"] == gid)
        .cloned()
        .expect("no cleanup operation");
    assert_eq!(cleanup["status"], "succeeded", "{cleanup}");
    assert_eq!(cleanup["outcomes"][0]["component_id"], cid);
    assert_eq!(cleanup["outcomes"][0]["status"], "confirmed");
    assert!(
        !w.get("/api/v1/scenes").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == sid)
    );
    assert_eq!(
        execute(&w, "group", gid, "group.remove", json!({})).await["status"],
        "succeeded"
    );
    assert!(
        w.get("/api/v1/groups").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn device_removal_rejects_a_stale_revision_and_running_work() {
    let w = World::start_options(false, 800).await;
    let (id, cid) = w.component().await;
    let stale = forget_request(&w, &id, false).await;
    execute(
        &w,
        "resource",
        &id,
        "device.settings",
        json!({"name":"Renamed"}),
    )
    .await;
    let response = w.submit(&stale).await;
    assert_eq!(response.status(), 409);
    let body = forget_request(&w, &id, false).await;
    let op: Value = w
        .submit(&request(
            "component",
            &cid,
            "switch.set",
            json!({"on":true}),
        ))
        .await
        .json()
        .await
        .unwrap();
    for _ in 0..100 {
        if w.get(&format!(
            "/api/v1/operations/{}",
            op["operation_id"].as_str().unwrap()
        ))
        .await["status"]
            == "running"
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(5)).await;
    }
    let response = w.submit(&body).await;
    assert_eq!(response.status(), 409);
    assert_eq!(
        response.json::<Value>().await.unwrap()["code"],
        "operation_conflict"
    );
    assert_eq!(
        w.complete(op["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    // The refused request runs once the work it waited for has finished.
    assert_eq!(w.submit(&body).await.status(), 202);
}
