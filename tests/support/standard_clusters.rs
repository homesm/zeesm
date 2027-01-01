use super::*;

fn component<'a>(resource: &'a Value, key: &str) -> &'a str {
    resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == key)
        .unwrap_or_else(|| panic!("missing component {key}: {resource}"))["id"]
        .as_str()
        .unwrap()
}

#[tokio::test]
async fn standard_clusters_are_typed_readable_writable_and_commandable_through_generic_access() {
    let w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &["--extra-clusters", "0403,0201,0102,0702"],
    )
    .await;
    let resources = w.get("/api/v1/resources").await;
    let device = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["components"].as_array().unwrap().len() > 1)
        .cloned()
        .unwrap();
    // Friendly components carry the generic capability of their cluster as well.
    let thermostat = component(&device, "thermostat");
    let cover = component(&device, "cover");
    component(&device, "pressure");
    component(&device, "metering");
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=component&target_id={thermostat}"
        ))
        .await;
    let offered = actions["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["action"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert!(offered.contains(&"zcl.write".to_owned()), "{offered:?}");
    let written = execute(
        &w,
        "component",
        thermostat,
        "zcl.write",
        json!({"attribute":"occupied_heating_setpoint","value":2150}),
    )
    .await;
    assert_eq!(written["status"], "succeeded", "{written}");
    let state = w
        .get(&format!(
            "/api/v1/resources/{}/state",
            device["id"].as_str().unwrap()
        ))
        .await;
    assert!(state.to_string().contains("heating_setpoint"), "{state}");
    let refused = w
        .submit(&request(
            "component",
            thermostat,
            "zcl.write",
            json!({"attribute":"local_temperature","value":1}),
        ))
        .await;
    assert_eq!(
        refused.status(),
        422,
        "read-only attributes are not writable"
    );
    let read = execute(
        &w,
        "component",
        cover,
        "zcl.read",
        json!({"attributes":["current_position_lift_percentage"]}),
    )
    .await;
    assert_eq!(read["status"], "succeeded", "{read}");
    let command = execute(
        &w,
        "component",
        cover,
        "zcl.command",
        json!({"command":"go_to_lift_percentage","arguments":{"percentageliftvalue":40}}),
    )
    .await;
    assert_eq!(command["status"], "succeeded", "{command}");
}

#[tokio::test]
async fn generic_discovery_describes_the_cluster_and_device_refusals_carry_its_status() {
    let mut w = World::start_extra(
        false,
        0,
        1,
        0,
        false,
        &[
            "--extra-clusters",
            "0003,0201",
            "--unsupported-attributes",
            "0201:0010",
        ],
    )
    .await;
    let resources = w.get("/api/v1/resources").await;
    let device = resources["items"][0].clone();
    let identify = component(&device, "gen_identify").to_owned();
    let thermostat = component(&device, "thermostat").to_owned();
    let path = format!("/api/v1/actions?target_kind=component&target_id={identify}");
    let actions = w.get(&path).await;
    let item = |action: &str| {
        actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["action"] == action)
            .cloned()
            .unwrap_or_else(|| panic!("{action}: {actions}"))
    };
    // Discovery describes the component's cluster from the daemon's own definitions.
    let read = item("zcl.read");
    assert_eq!(read["zcl"]["cluster_id"], 3, "{read}");
    assert_eq!(
        read["zcl"]["attributes"],
        json!([{"name":"identify_time","id":0,"data_type":"uint16","access":"read_write"}])
    );
    let uint16 = json!({"type":"integer","minimum":0,"maximum":65535});
    assert_eq!(item("zcl.write")["zcl"]["attributes"][0]["schema"], uint16);
    let command = item("zcl.command");
    let identify_command = command["zcl"]["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "identify")
        .cloned()
        .unwrap();
    assert_eq!(
        identify_command["arguments"],
        json!([{"name":"identifytime","data_type":"uint16","schema":uint16}])
    );
    assert!(
        actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| !a["action"].as_str().unwrap().starts_with("zcl."))
            .all(|a| a.get("zcl").is_none()),
        "{actions}"
    );

    // A read reports values and the device's own status for attributes it lacks.
    let read = execute(
        &w,
        "component",
        &thermostat,
        "zcl.read",
        json!({"attributes":["local_temperature_calibration","occupied_heating_setpoint"]}),
    )
    .await;
    assert_eq!(read["status"], "succeeded", "{read}");
    assert!(
        read["result"]["values"]
            .get("occupied_heating_setpoint")
            .is_some(),
        "{read}"
    );
    assert_eq!(
        read["result"]["unsupported_attributes"],
        json!([16]),
        "{read}"
    );
    assert_eq!(
        read["result"]["attribute_statuses"],
        json!([{"attribute":16,"status":0x86}]),
        "{read}"
    );
    let refused = execute(
        &w,
        "component",
        &thermostat,
        "zcl.write",
        json!({"attribute":"local_temperature_calibration","value":5}),
    )
    .await;
    assert_eq!(refused["status"], "failed", "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("status 0x86")),
        "{refused}"
    );
    let identified = execute(
        &w,
        "component",
        &identify,
        "zcl.command",
        json!({"command":"identify","arguments":{"identifytime":5}}),
    )
    .await;
    assert_eq!(identified["status"], "succeeded", "{identified}");

    // A read-only principal discovers reads but neither writes nor commands.
    let viewer = w.grant("viewer", &["read"], &[]).await;
    let limited: Value = w
        .client
        .get(format!("{}{path}", w.url))
        .bearer_auth(&viewer)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let offered = limited["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["action"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(offered.contains(&"zcl.read"), "{offered:?}");
    assert!(
        !offered.contains(&"zcl.write") && !offered.contains(&"zcl.command"),
        "{offered:?}"
    );
}
