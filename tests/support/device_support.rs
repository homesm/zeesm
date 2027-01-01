use super::*;

/// A Tuya manufacturer name no imported fingerprint knows.
const UNKNOWN_TUYA: &str = "_TZE200_zeesmsupport";

/// Let the emulated first device report `(cluster, attribute, value)` triples, in order.
fn report(simulation: &std::path::Path, values: &[(u16, u16, Value)]) {
    let values = values
        .iter()
        .map(|(cluster, attribute, value)| {
            json!({"endpoint":1,"cluster":cluster,"attribute":attribute,"value":value})
        })
        .collect::<Vec<_>>();
    std::fs::write(
        simulation.join("attributes.json"),
        json!(values).to_string(),
    )
    .unwrap();
}
/// The device's recording once `ready` holds for it, polled for at most ten seconds.
async fn recording_until(w: &World, id: &str, ready: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..100 {
        let recording = w.get(&format!("/api/v1/resources/{id}/support")).await;
        if ready(&recording) {
            return recording;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("the recording did not reach the expected state");
}
fn records<'a>(recording: &'a Value, kind: &str) -> Vec<&'a Value> {
    recording["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] == kind)
        .collect()
}
async fn wait_value(w: &World, id: &str, component: &str, property: &str, expected: Value) {
    let path = format!("{component}/{property}");
    for _ in 0..100 {
        let state = w.get(&format!("/api/v1/resources/{id}/state")).await;
        if state["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["path"] == path && v["observation"]["value"] == expected)
        {
            return;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("{property} did not become {expected}");
}
async fn post(w: &World, path: &str, body: Value) -> reqwest::Response {
    w.client
        .post(format!("{}{path}", w.url))
        .bearer_auth(&w.token)
        .json(&body)
        .send()
        .await
        .unwrap()
}
/// Submit a local profile change with the current local profile revision.
async fn local_change(w: &World, action: &str, arguments: Value) -> reqwest::Response {
    let mut body = request("service", "daemon", action, arguments);
    body["expected_revision"] = w.get("/api/v1/local-profiles").await["revision"].clone();
    w.submit_settled(&body).await
}
async fn local_change_done(w: &World, action: &str, arguments: Value) -> Value {
    let response = local_change(w, action, arguments).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let accepted: Value = response.json().await.unwrap();
    w.complete(accepted["operation_id"].as_str().unwrap()).await
}
fn component<'a>(resource: &'a Value, key: &str) -> &'a str {
    resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == key)
        .unwrap_or_else(|| panic!("no component {key}: {resource}"))["id"]
        .as_str()
        .unwrap()
}

#[tokio::test]
async fn an_unknown_tuya_device_is_recorded_drafted_and_works_with_a_local_profile() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    std::fs::write(&attributes, "[]").unwrap();
    let mut w = World::start_extra(
        false,
        0,
        1,
        0,
        false,
        &[
            "--tuya",
            UNKNOWN_TUYA,
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    // Basic, Groups, Scenes and the Tuya cluster: nothing interprets this device.
    assert_eq!(resource["profile_id"], "unresolved", "{resource}");
    let id = resource["id"].as_str().unwrap().to_owned();
    let ieee = resource["external_ids"]["ieee"]
        .as_str()
        .unwrap()
        .to_owned();
    let support = format!("/api/v1/resources/{id}/support");
    assert_eq!(w.get(&support).await["state"], "none");
    // A step before any recording is refused.
    let early = w
        .submit(&request(
            "resource",
            &id,
            "device.support.step",
            json!({"key":"press_once"}),
        ))
        .await;
    assert_eq!(early.status(), 409);
    assert_eq!(
        early.json::<Value>().await.unwrap()["code"],
        "support_recording_inactive"
    );
    let started = execute(
        &w,
        "resource",
        &id,
        "device.support.start",
        json!({"duration_s":600}),
    )
    .await;
    assert_eq!(started["status"], "succeeded", "{started}");
    // One recording at a time.
    let twice = w
        .submit(&request("resource", &id, "device.support.start", json!({})))
        .await;
    assert_eq!(twice.status(), 409);
    assert_eq!(
        twice.json::<Value>().await.unwrap()["code"],
        "support_recording_active"
    );
    let bad_key = w
        .submit(&request(
            "resource",
            &id,
            "device.support.step",
            json!({"key":"Press Once"}),
        ))
        .await;
    assert_eq!(bad_key.status(), 422);
    let step = execute(
        &w,
        "resource",
        &id,
        "device.support.step",
        json!({"key":"press_once","note":"child lock button"}),
    )
    .await;
    assert_eq!(step["status"], "succeeded", "{step}");
    report(
        simulation.path(),
        &[(0xef00, 1, json!(true)), (0xef00, 2, json!(215))],
    );
    let recording = recording_until(&w, &id, |r| records(r, "reading").len() >= 2).await;
    for reading in records(&recording, "reading") {
        assert_eq!(reading["step"], 0, "{reading}");
        assert_eq!(reading["cluster"], 0xef00, "{reading}");
        assert_eq!(reading["interpreted"], json!([]), "{reading}");
    }
    assert_eq!(recording["steps"][0]["key"], "press_once");
    assert_eq!(recording["steps"][0]["note"], "child lock button");
    // A page after the last record is empty and names the same cursor.
    let last = recording["next"].as_u64().unwrap();
    let later = w.get(&format!("{support}?after={last}")).await;
    assert_eq!(later["records"], json!([]));
    assert_eq!(later["next"], last);
    // The emulated device answers discovery; its Tuya cluster refuses it.
    let discovered = execute(&w, "resource", &id, "device.support.discover", json!({})).await;
    assert_eq!(discovered["status"], "succeeded", "{discovered}");
    assert_eq!(
        discovered["result"]["summary"]["clusters"], 4,
        "{discovered}"
    );
    let recording = w.get(&support).await;
    let clusters = recording["discovery"].as_array().unwrap();
    assert_eq!(clusters.len(), 4, "{recording}");
    let tuya = clusters.iter().find(|d| d["cluster"] == 0xef00).unwrap();
    assert_eq!(tuya["status"], "unsupported");
    let basic = clusters.iter().find(|d| d["cluster"] == 0).unwrap();
    assert!(
        basic["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == 5 && a["data_type"] == 0x42),
        "{basic}"
    );
    // The draft composes and names both datapoints by number, with the step that changed them.
    let draft = w.get(&format!("{support}/draft")).await;
    let source = draft["source"].as_str().unwrap().to_owned();
    for expected in [
        "compose = true",
        "property = \"dp_1\"\ntype = \"bool\"\naccess = \"read\"",
        "property = \"dp_2\"\ntype = \"value\"\naccess = \"read\"",
        "# datapoint 2: changed during press_once; values seen: 215",
        &format!("manufacturer = \"{UNKNOWN_TUYA}\""),
    ] {
        assert!(source.contains(expected), "{expected}\n{source}");
    }
    // The support file is an attachment whose IEEE address is only the prefix.
    let bundle = w
        .client
        .get(format!("{}{support}/bundle", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(bundle.status(), 200);
    let disposition = bundle.headers()["content-disposition"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        disposition.starts_with("attachment; filename=\"zeesm-support-TS0601-"),
        "{disposition}"
    );
    let text = bundle.text().await.unwrap();
    assert!(
        !text.contains(ieee.trim_start_matches("0x")),
        "the full IEEE address leaked"
    );
    let file: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(file["format"], "zeesm-support-bundle");
    assert_eq!(
        file["device"]["ieee_prefix"],
        format!("{}:{}:{}", &ieee[2..4], &ieee[4..6], &ieee[6..8])
    );
    assert_eq!(file["device"]["model"], "TS0601");
    assert_eq!(file["recording"]["steps"][0]["key"], "press_once");
    assert_eq!(file["draft"]["source"], source.as_str());
    // A person names the datapoints after the steps.
    let edited = source
        .replace(
            "property = \"dp_1\"\ntype = \"bool\"\naccess = \"read\"",
            "property = \"child_lock\"\ntype = \"bool\"\naccess = \"read_write\"",
        )
        .replace(
            "property = \"dp_2\"\ntype = \"value\"\naccess = \"read\"",
            "property = \"temperature\"\ntype = \"value\"\naccess = \"read\"\nnumerator = 1\ndenominator = 10\nunit = \"°C\"",
        );
    assert!(edited.contains("child_lock") && edited.contains("temperature"));
    let invalid = post(
        &w,
        "/api/v1/local-profiles/validate",
        json!({"source": edited.replace("type = \"bool\"", "type = \"boolean\"")}),
    )
    .await
    .json::<Value>()
    .await
    .unwrap();
    assert_eq!(invalid["valid"], false, "{invalid}");
    assert_eq!(
        invalid["errors"][0]["path"], "/datapoints/0/type",
        "{invalid}"
    );
    let validation = post(
        &w,
        "/api/v1/local-profiles/validate",
        json!({"source": edited}),
    )
    .await
    .json::<Value>()
    .await
    .unwrap();
    assert_eq!(validation["valid"], true, "{validation}");
    assert_eq!(validation["devices"][0]["resource_id"], id.as_str());
    assert_eq!(validation["devices"][0]["effect"], "automatic");
    // Service discovery offers the change with the local profile revision it needs.
    let discovery = w
        .get("/api/v1/actions?target_kind=service&target_id=daemon")
        .await;
    let offered = discovery["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == "profile.local.install")
        .unwrap_or_else(|| panic!("{discovery}"));
    assert_eq!(offered["available"], true);
    assert_eq!(
        offered["revision"],
        w.get("/api/v1/local-profiles").await["revision"]
    );
    let installed = local_change_done(&w, "profile.local.install", json!({"source": edited})).await;
    assert_eq!(installed["status"], "succeeded", "{installed}");
    assert_eq!(installed["result"]["changed"], json!([id]));
    let profile = installed["result"]["profile_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(profile, "local.tze200_zeesmsupport.ts0601");
    let resource = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(resource["profile_id"], profile.as_str());
    let datapoints = component(&resource, "datapoints").to_owned();
    let capability = &resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "datapoints")
        .unwrap()["capabilities"][0];
    assert_eq!(capability["id"], "zeesm.datapoints");
    assert_eq!(capability["properties"]["temperature"]["unit"], "°C");
    assert_eq!(capability["properties"]["temperature"]["access"], "read");
    assert!(
        capability["commands"]["tuya.set"]["arguments"]["properties"]["child_lock"].is_object()
    );
    report(simulation.path(), &[(0xef00, 2, json!(230))]);
    wait_value(&w, &id, &datapoints, "temperature", json!(23.0)).await;
    let set = execute(
        &w,
        "component",
        &datapoints,
        "tuya.set",
        json!({"child_lock":true}),
    )
    .await;
    assert_eq!(set["status"], "succeeded", "{set}");
    wait_value(&w, &id, &datapoints, "child_lock", json!(true)).await;
    // A read-only datapoint refuses writes at admission.
    let refused = w
        .submit(&request(
            "component",
            &datapoints,
            "tuya.set",
            json!({"temperature":20}),
        ))
        .await;
    assert_eq!(refused.status(), 422);
    // The recording kept the gateway's operations on the device and what it now understands.
    let recording = recording_until(&w, &id, |r| {
        records(r, "reading")
            .iter()
            .any(|x| x["attribute"] == 2 && x["interpreted"] == json!(["temperature"]))
    })
    .await;
    assert!(
        records(&recording, "operation")
            .iter()
            .any(|o| o["action"] == "tuya.set" && o["status"] == "succeeded"),
        "{recording}"
    );
    // The same identity and version with other source is refused.
    let conflict = local_change(
        &w,
        "profile.local.install",
        json!({"source": format!("{edited}\n# edited again\n")}),
    )
    .await;
    assert_eq!(conflict.status(), 409);
    assert_eq!(
        conflict.json::<Value>().await.unwrap()["code"],
        "profile_version_exists"
    );
    // The profile and the device's interpretation survive a restart; the recording does not.
    w.restart().await;
    let resource = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(resource["profile_id"], profile.as_str());
    assert_eq!(w.get(&support).await["state"], "none");
    let list = w.get("/api/v1/local-profiles").await;
    assert_eq!(list["profiles"][0]["id"], profile.as_str());
    assert_eq!(list["profiles"][0]["devices"], json!([id]));
    let stored = w.get(&format!("/api/v1/local-profiles/{profile}")).await;
    assert_eq!(stored["source"], edited.as_str());
    let profiles = w.get("/api/v1/profiles").await;
    assert!(
        profiles["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == profile.as_str() && p["trust"] == "local"),
        "{profiles}"
    );
    // A stale revision is refused; removal returns the device to automatic matching.
    let mut stale = request(
        "service",
        "daemon",
        "profile.local.remove",
        json!({"profile_id": profile}),
    );
    stale["expected_revision"] = json!("0000000000000000");
    assert_eq!(w.submit(&stale).await.status(), 409);
    let removed =
        local_change_done(&w, "profile.local.remove", json!({"profile_id": profile})).await;
    assert_eq!(removed["status"], "succeeded", "{removed}");
    assert_eq!(removed["result"]["changed"], json!([id]));
    let resource = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(resource["profile_id"], "unresolved");
    assert_eq!(w.get("/api/v1/local-profiles").await["profiles"], json!([]));
}

#[tokio::test]
async fn manufacturer_attributes_compose_with_standard_clusters_and_recordings_need_diagnostics() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    std::fs::write(&attributes, "[]").unwrap();
    let mut w = World::start_extra(
        false,
        0,
        1,
        0,
        false,
        &[
            "--identity",
            "Example:Relay",
            "--extra-clusters",
            "fcc0",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let output = component(&resource, "output").to_owned();
    let support = format!("/api/v1/resources/{id}/support");
    assert_eq!(
        execute(&w, "resource", &id, "device.support.start", json!({})).await["status"],
        "succeeded"
    );
    report(simulation.path(), &[(0xfcc0, 9, json!(1))]);
    recording_until(&w, &id, |r| {
        records(r, "reading")
            .iter()
            .any(|x| x["cluster"] == 0xfcc0 && x["interpreted"] == json!([]))
    })
    .await;
    // Without discovery the attribute's type is unknown and the draft says so.
    let draft = w.get(&format!("{support}/draft")).await;
    assert!(
        draft["notes"]
            .to_string()
            .contains("0x0009 of cluster 0xfcc0"),
        "{draft}"
    );
    assert_eq!(
        execute(&w, "resource", &id, "device.support.discover", json!({})).await["status"],
        "succeeded"
    );
    let source = w.get(&format!("{support}/draft")).await["source"]
        .as_str()
        .unwrap()
        .to_owned();
    let entry = "cluster = 0xFCC0\nattribute = 0x0009\ndata_type = 0x20\nproperty = \"attribute_fcc0_0009\"\naccess = \"read\"";
    assert!(source.contains(entry), "{source}");
    let edited = source.replace(
        entry,
        "cluster = 0xFCC0\nattribute = 0x0009\ndata_type = 0x20\nproperty = \"operation_mode\"\naccess = \"read_write\"\nminimum = 0\nmaximum = 2",
    );
    let installed = local_change_done(&w, "profile.local.install", json!({"source": edited})).await;
    assert_eq!(installed["status"], "succeeded", "{installed}");
    // The standard composition keeps its switch; the profile adds the manufacturer setting.
    let resource = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(resource["profile_id"], "local.example.relay");
    assert_eq!(component(&resource, "output"), output);
    let settings = component(&resource, "manufacturer_attributes").to_owned();
    let set = execute(
        &w,
        "component",
        &settings,
        "vendor.set",
        json!({"operation_mode":2}),
    )
    .await;
    assert_eq!(set["status"], "succeeded", "{set}");
    wait_value(&w, &id, &settings, "operation_mode", json!(2)).await;
    let outside = w
        .submit(&request(
            "component",
            &settings,
            "vendor.set",
            json!({"operation_mode":3}),
        ))
        .await;
    assert_eq!(outside.status(), 422);
    assert_eq!(
        execute(&w, "component", &settings, "vendor.read", json!({})).await["status"],
        "succeeded"
    );
    assert_eq!(
        execute(&w, "component", &output, "switch.set", json!({"on":true})).await["status"],
        "succeeded"
    );
    // Recordings belong to diagnostics: a read-only principal can neither read nor start one.
    let viewer = w.grant("viewer", &["read"], &[]).await;
    let refused = w
        .client
        .get(format!("{}{support}", w.url))
        .bearer_auth(&viewer)
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);
    let start = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&viewer)
        .json(&request("resource", &id, "device.support.start", json!({})))
        .send()
        .await
        .unwrap();
    assert_eq!(start.status(), 403);
    let install = w
        .client
        .post(format!("{}/api/v1/local-profiles/validate", w.url))
        .bearer_auth(&viewer)
        .json(&json!({"source": edited}))
        .send()
        .await
        .unwrap();
    assert_eq!(install.status(), 403);
}

#[tokio::test]
async fn a_rebadged_tuya_device_reuses_a_known_definition_through_same_as() {
    // A known datapoint device with a writable datapoint, selected by its name pair alone.
    let devices = zeesm::tuya::devices();
    let known = zeesm::tuya::fingerprints()
        .iter()
        .find(|f| {
            f.model.get() == "TS0601"
                && zeesm::tuya::device(f.manufacturer.get(), f.model.get()).is_some_and(|d| {
                    std::ptr::eq(d, &devices[usize::from(f.device)])
                        && d.datapoints.iter().any(|p| p.write.is_some())
                })
        })
        .unwrap();
    let device = &devices[usize::from(known.device)];
    let mut w = World::start_extra(false, 0, 1, 0, false, &["--tuya", UNKNOWN_TUYA]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    assert_eq!(resource["profile_id"], "unresolved");
    let source = format!(
        "schema_version = 1\nid = \"local.example.rebadged\"\nversion = \"1.0.0\"\nruntime_api = 1\nvendor = \"Example\"\nmodel = \"Rebadged\"\nsame_as = {{ manufacturer = {:?}, model = \"TS0601\" }}\ncomponents = []\nmappings = []\n\n[[matches]]\nmanufacturer = \"{UNKNOWN_TUYA}\"\nmodel = \"TS0601\"\nendpoint = 1\ninput_clusters = [0, 61184]\n",
        known.manufacturer.get()
    );
    let installed = local_change_done(&w, "profile.local.install", json!({"source": source})).await;
    assert_eq!(installed["status"], "succeeded", "{installed}");
    let resource = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(resource["profile_id"], "local.example.rebadged");
    let tuya = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "tuya")
        .unwrap_or_else(|| panic!("{resource}"));
    assert_eq!(
        tuya["capabilities"][0]["id"],
        format!("zeesm.tuya.{}", device.key.get())
    );
    // The alias profile's own identity names the plan; a restart keeps it.
    w.restart().await;
    assert_eq!(
        w.get(&format!("/api/v1/resources/{id}")).await["profile_id"],
        "local.example.rebadged"
    );
}
