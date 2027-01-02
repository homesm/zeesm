use super::*;

async fn setup_operations(w: &World) -> Vec<Value> {
    w.get("/api/v1/operations?limit=250").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| ["binding.set", "reporting.configure"].contains(&o["action"].as_str().unwrap()))
        .cloned()
        .collect()
}

#[tokio::test]
async fn interviewed_devices_get_coordinator_bindings_and_reporting_once() {
    let mut w = World::start_fixture(false, 0, 4).await;
    assert!(setup_operations(&w).await.is_empty());
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        config.replace(
            "[device_setup]\nenabled=false",
            "[device_setup]\nenabled=true",
        ),
    )
    .unwrap();
    w.restart().await;
    let (_, component) = w.component().await;
    let mut binding = Value::Null;
    for _ in 0..150 {
        binding = w.get("/api/v1/bindings").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| {
                b["source"] == component.as_str()
                    && b["cluster"] == 6
                    && b["destination"] == json!({"kind":"network","id":NETWORK})
            })
            .cloned()
            .unwrap_or(Value::Null);
        if binding["status"] == "confirmed" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    assert_eq!(binding["status"], "confirmed", "{binding}");
    // Wait for every planned step to settle, then verify the reporting readback.
    let mut settled = vec![];
    for _ in 0..150 {
        settled = setup_operations(&w).await;
        if settled.iter().any(|o| o["action"] == "reporting.configure")
            && settled
                .iter()
                .all(|o| !["queued", "running"].contains(&o["status"].as_str().unwrap()))
        {
            tokio::time::sleep(Wait::from_secs(2)).await;
            if setup_operations(&w).await.len() == settled.len() {
                break;
            }
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    assert!(
        settled.iter().all(|o| o["status"] == "succeeded"),
        "{settled:#?}"
    );
    let read = execute(
        &w,
        "component",
        &component,
        "reporting.read",
        json!({"property":"on"}),
    )
    .await;
    assert_eq!(read["status"], "succeeded", "{read}");
    assert_eq!(read["result"]["configuration"]["minimum_interval_s"], 0);
    assert_eq!(read["result"]["configuration"]["maximum_interval_s"], 3600);
    // The durable outcome prevents repeating the plan after restart.
    w.restart().await;
    tokio::time::sleep(Wait::from_secs(5)).await;
    assert_eq!(setup_operations(&w).await.len(), settled.len());
}

#[tokio::test]
async fn ikea_blinds_with_new_firmware_get_the_long_check_in_interval() {
    for (firmware, expected) in [("24.4.5", true), ("2.3.088", false)] {
        let mut w = World::start_extra(
            false,
            0,
            1,
            0,
            false,
            &[
                "--identity",
                "IKEA of Sweden:FYRTUR block-out roller blind",
                "--extra-clusters",
                "0102,0020",
                "--firmware",
                firmware,
            ],
        )
        .await;
        enable_setup(&mut w).await;
        let write = |ops: &Value| {
            ops["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|o| o["action"] == "zcl.write")
                .cloned()
        };
        let mut found = None;
        for _ in 0..60 {
            let ops = w.get("/api/v1/operations?limit=250").await;
            found = write(&ops);
            let settled =
                w.get("/api/v1/resources").await["items"][0]["profile_id"] != "unresolved"
                    && ops["items"].as_array().unwrap().iter().any(|o| {
                        o["action"] == "reporting.configure" && o["status"] == "succeeded"
                    });
            if found.as_ref().is_some_and(|o| o["status"] == "succeeded") || (!expected && settled)
            {
                break;
            }
            tokio::time::sleep(Wait::from_millis(200)).await;
        }
        if expected {
            let op = found.unwrap_or_else(|| panic!("no check-in write for {firmware}"));
            assert_eq!(op["status"], "succeeded", "{op}");
        } else {
            assert!(found.is_none(), "{firmware}: {found:?}");
        }
    }
}

async fn coordinator_binding(w: &World, component: &str, cluster: u16) -> Value {
    w.get("/api/v1/bindings").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| {
            b["source"] == component
                && b["cluster"] == cluster
                && b["destination"] == json!({"kind":"network","id":NETWORK})
        })
        .cloned()
        .unwrap_or(Value::Null)
}

#[tokio::test]
async fn reinterview_retires_setup_bindings_of_dropped_parts_and_sets_up_again() {
    let mut w = World::start_extra(
        false,
        0,
        1,
        0,
        false,
        &[
            "--standard-capabilities",
            "--interview-result-mode",
            "changed",
        ],
    )
    .await;
    enable_setup(&mut w).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let key = |key: &str| {
        resource["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["key"] == key)
            .unwrap_or_else(|| panic!("no {key} component: {resource}"))["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let (battery, temperature) = (key("battery"), key("temperature"));
    let mut automatic = Value::Null;
    for _ in 0..150 {
        automatic = coordinator_binding(&w, &battery, 1).await;
        if automatic["status"] == "confirmed"
            && coordinator_binding(&w, &temperature, 1026).await["status"] == "confirmed"
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    assert_eq!(automatic["status"], "confirmed", "{automatic}");
    assert_eq!(automatic["origin"], "device_setup", "{automatic}");
    let first = coordinator_binding(&w, &temperature, 1026).await;
    let id = resource["id"].as_str().unwrap();
    let mut body = request("resource", id, "device.interview", json!({}));
    body["expected_revision"] = w.get(&format!("/api/v1/resources/{id}")).await["revision"].clone();
    let accepted: Value = w.submit(&body).await.json().await.unwrap();
    let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    // The battery part is gone, but its setup binding is no reason to refuse or report.
    assert_eq!(done["status"], "succeeded", "{done}");
    assert!(done["result"].get("removed").is_none(), "{done}");
    let after = w.get(&format!("/api/v1/resources/{id}")).await;
    assert!(
        !after["components"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == battery.as_str())
    );
    // The unbind completes and drops the record; setup binds the kept part again.
    let mut again = Value::Null;
    for _ in 0..150 {
        again = coordinator_binding(&w, &temperature, 1026).await;
        if coordinator_binding(&w, &battery, 1).await.is_null()
            && again["status"] == "confirmed"
            && again["revision"] != first["revision"]
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    assert!(coordinator_binding(&w, &battery, 1).await.is_null());
    assert_eq!(again["status"], "confirmed", "{again}");
    assert_ne!(again["revision"], first["revision"], "{again}");
    assert_eq!(again["origin"], "device_setup");
    let unbind = w.get("/api/v1/operations?limit=250").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["action"] == "binding.remove" && o["target"]["id"] == automatic["id"])
        .cloned()
        .unwrap_or(Value::Null);
    assert_eq!(unbind["status"], "succeeded", "{unbind}");
}

#[tokio::test]
async fn colour_temperature_lights_report_their_colour_and_kajplats_bulbs_are_ikea() {
    // The IKEA KAJPLATS E27 WS globe 470lm reports a placeholder manufacturer name and only
    // colour temperature (ColorCapabilities 0x10).
    let mut w = World::start_extra(
        false,
        0,
        1,
        0,
        false,
        &[
            "--identity",
            "LED Light0x07C2:KAJPLATS E27 WS globe 470lm",
            "--color-capabilities",
            "16",
            "--extra-clusters",
            "0008",
        ],
    )
    .await;
    enable_setup(&mut w).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    assert_eq!(resource["manufacturer"], "IKEA of Sweden", "{resource}");
    let id = resource["id"].as_str().unwrap();
    // The interview keeps what the device reported.
    let interview = w.get(&format!("/api/v1/resources/{id}/interview")).await;
    assert_eq!(
        interview["descriptor"]["manufacturer"], "LED Light0x07C2",
        "{interview}"
    );
    let component = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "color_temperature")
        .unwrap_or_else(|| panic!("no colour temperature component: {resource}"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut binding = Value::Null;
    let mut reports = vec![];
    for _ in 0..150 {
        binding = coordinator_binding(&w, &component, 0x0300).await;
        reports = setup_operations(&w)
            .await
            .into_iter()
            .filter(|o| {
                o["action"] == "reporting.configure" && o["target"]["id"] == component.as_str()
            })
            .collect();
        if binding["status"] == "confirmed" && reports.iter().any(|o| o["status"] == "succeeded") {
            break;
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    assert_eq!(binding["status"], "confirmed", "{binding}");
    assert_eq!(binding["origin"], "device_setup", "{binding}");
    assert_eq!(reports.len(), 1, "{reports:#?}");
    assert_eq!(reports[0]["status"], "succeeded", "{reports:#?}");
    let read = execute(
        &w,
        "component",
        &component,
        "reporting.read",
        json!({"property":"color_temperature_mired"}),
    )
    .await;
    assert_eq!(read["status"], "succeeded", "{read}");
    assert_eq!(read["result"]["configuration"]["minimum_interval_s"], 10);
    assert_eq!(read["result"]["configuration"]["maximum_interval_s"], 3600);
    // One Color Control binding for the light, whichever colour parts it has.
    let colour_bindings = w.get("/api/v1/bindings").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["cluster"] == 0x0300)
        .count();
    assert_eq!(colour_bindings, 1);
    // Switching it on with a level sends On first: the bulb ignores Move to Level with On/Off
    // from off when the level does not change or a colour command follows at once.
    let level = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "level")
        .unwrap_or_else(|| panic!("no level component: {resource}"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let on = execute(
        &w,
        "component",
        &level,
        "level.set",
        json!({"level":26,"with_on_off":true}),
    )
    .await;
    assert_eq!(on["status"], "succeeded", "{on}");
    assert_eq!(
        on["result"]["frames"],
        json!([{"cluster":6,"command_hex":"01"},{"cluster":8,"command_hex":"041a0000"}]),
        "{on}"
    );
    // A level change without switching on is the standard command alone.
    let dim = execute(&w, "component", &level, "level.set", json!({"level":60})).await;
    assert_eq!(
        dim["result"]["frames"],
        json!([{"cluster":8,"command_hex":"003c0000"}]),
        "{dim}"
    );
}

/// Turn on automatic device setup, which test worlds start with disabled.
pub(super) async fn enable_setup(w: &mut World) {
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        config.replace(
            "[device_setup]\nenabled=false",
            "[device_setup]\nenabled=true",
        ),
    )
    .unwrap();
    w.restart().await;
}
