use super::*;

async fn rejected(w: &World, id: &str, action: &str, arguments: Value) {
    let r = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&request("component", id, action, arguments))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 422, "{}", r.text().await.unwrap());
}
#[tokio::test]
async fn native_color_commands_ranges_quantization_reporting_and_restart() {
    let mut w = World::start_extra(false, &["--color-capabilities", "25"]).await;
    let r = w.get("/api/v1/resources").await["items"][0].clone();
    let rid = r["id"].as_str().unwrap();
    let xy = component(&r, "color_xy");
    let hs = component(&r, "color_hs");
    let ct = component(&r, "color_temperature");
    let mode = component(&r, "color_mode");
    assert_eq!(r["components"].as_array().unwrap().len(), 7);
    let discovery = w
        .get(&format!(
            "/api/v1/actions?target_kind=component&target_id={ct}"
        ))
        .await;
    let set = discovery["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == "color.temperature.set")
        .unwrap();
    assert_eq!(set["arguments"]["properties"]["mired"]["minimum"], 153);
    assert_eq!(set["arguments"]["properties"]["mired"]["maximum"], 500);
    let mut last = Value::Null;
    for (id, action, args, expected, mode_value) in [
        (
            xy,
            "color.xy.set",
            json!({"x":0.5,"y":0.25,"transition_ms":123}),
            vec![("color_x", json!(0.5)), ("color_y", json!(0.25))],
            "xy",
        ),
        (
            hs,
            "color.hs.set",
            json!({"hue":180,"saturation":50,"transition_ms":6553400}),
            vec![("hue", json!(180.0)), ("saturation", json!(50.0))],
            "hs",
        ),
        (
            ct,
            "color.temperature.set",
            json!({"mired":500}),
            vec![("color_temperature_mired", json!(500))],
            "temperature",
        ),
        (
            ct,
            "color.temperature.set",
            json!({"mired":153}),
            vec![("color_temperature_mired", json!(153))],
            "temperature",
        ),
    ] {
        let op = w.execute("component", id, action, args).await;
        assert_eq!(op["status"], "succeeded", "{op}");
        assert!(
            op["evidence"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["kind"] == "protocol_response")
        );
        // Unsolicited native reports update state independently; protocol acceptance
        // alone must never be advertised as a correlated physical observation.
        assert!(
            !op["evidence"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["kind"] == "observed_state")
        );
        assert_eq!(
            op["state_expectations"].as_array().unwrap().len(),
            expected.len() + 1
        );
        for (property, value) in expected {
            w.wait_value(rid, id, property, value).await;
        }
        w.wait_value(rid, mode, "color_mode", json!(mode_value))
            .await;
        w.wait_value(rid, component(&r, "output"), "on", json!(false))
            .await;
        last = op;
        tokio::time::sleep(Wait::from_millis(300)).await;
    }
    for (id, action, args) in [
        (xy, "color.xy.set", json!({"x":1,"y":0.3})),
        (xy, "color.xy.set", json!({"x":0.3,"y":-0.1})),
        (xy, "color.xy.set", json!({"x":0.3})),
        (
            xy,
            "color.xy.set",
            json!({"x":0.3,"y":0.3,"transition_ms":6553401}),
        ),
        (hs, "color.hs.set", json!({"hue":361,"saturation":50})),
        (hs, "color.hs.set", json!({"hue":100,"saturation":101})),
        (ct, "color.temperature.set", json!({"mired":152})),
        (ct, "color.temperature.set", json!({"mired":501})),
        (ct, "color.temperature.set", json!({"mired":200.5})),
        (xy, "color.temperature.set", json!({"mired":200})),
    ] {
        rejected(&w, id, action, args).await;
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    let interview = w.get(&format!("/api/v1/resources/{rid}/interview")).await;
    for option in interview["reporting"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["cluster"] == 768)
    {
        let id = option["component_id"].as_str().unwrap();
        let mut args =
            json!({"property":option["property"],"minimum_interval_s":5,"maximum_interval_s":300});
        if option["change_required"] == true {
            args["change_raw"] = json!(2);
        }
        let mut body = request("component", id, "reporting.configure", args);
        body["expected_revision"] = r["revision"].clone();
        let accepted = w.submit(&body).await;
        let op = w.complete(accepted["operation_id"].as_str().unwrap()).await;
        assert_eq!(op["status"], "succeeded", "{op}");
        assert_eq!(op["result"]["verified"], true);
        tokio::time::sleep(Wait::from_millis(250)).await;
    }
    w.restart().await;
    assert_eq!(
        w.get(&format!("/api/v1/resources/{rid}")).await["components"],
        r["components"]
    );
    assert_eq!(
        w.get(&format!(
            "/api/v1/operations/{}",
            last["operation_id"].as_str().unwrap()
        ))
        .await["evidence"],
        last["evidence"]
    );
    assert_eq!(
        w.execute("component", xy, "device.read", json!({})).await["status"],
        "succeeded"
    );
}
#[tokio::test]
async fn native_color_subset_discovery_and_invalid_limits_never_advertise_unsupported_control() {
    for (bits, keys) in [
        ("0", vec![]),
        ("1", vec!["color_hs"]),
        ("8", vec!["color_xy"]),
        ("16", vec!["color_temperature"]),
    ] {
        let w = World::start_extra(false, &["--color-capabilities", bits]).await;
        let r = w.get("/api/v1/resources").await["items"][0].clone();
        let components = r["components"].as_array().unwrap();
        for key in ["color_hs", "color_xy", "color_temperature"] {
            assert_eq!(
                components.iter().any(|c| c["key"] == key),
                keys.contains(&key),
                "{bits}"
            );
        }
        let actions = w
            .get(&format!(
                "/api/v1/actions?target_kind=component&target_id={}",
                component(&r, "output")
            ))
            .await;
        assert!(
            !actions["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["action"].as_str().unwrap().starts_with("color."))
        );
    }
    let w = World::start_extra(
        false,
        &[
            "--color-capabilities",
            "16",
            "--color-metadata-mode",
            "invalid-range",
        ],
    )
    .await;
    let r = w.get("/api/v1/resources").await["items"][0].clone();
    let id = component(&r, "color_temperature");
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=component&target_id={id}"
        ))
        .await;
    let action = actions["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == "color.temperature.set")
        .unwrap();
    assert_eq!(action["available"], false);
    assert_eq!(
        action["unavailable_reason"],
        "color_temperature_range_unverified"
    );
    rejected(&w, id, "color.temperature.set", json!({"mired":250})).await;
}
#[tokio::test]
async fn native_color_faults_distinguish_response_from_observation_and_unknown_outcome() {
    for (fault, status) in [
        ("reject", "failed"),
        ("no-reports", "succeeded"),
        ("mismatch", "succeeded"),
        ("drop", "unknown"),
    ] {
        let w = World::start_extra(
            false,
            &["--color-capabilities", "25", "--color-command-mode", fault],
        )
        .await;
        let r = w.get("/api/v1/resources").await["items"][0].clone();
        let mut req = request(
            "component",
            component(&r, "color_xy"),
            "color.xy.set",
            json!({"x":0.5,"y":0.25}),
        );
        req["timeout_ms"] = json!(3000);
        let admitted = w.submit(&req).await;
        let op = w.complete(admitted["operation_id"].as_str().unwrap()).await;
        assert_eq!(op["status"], status, "{fault}: {op}");
        let observed = op["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "observed_state");
        assert!(observed.is_none(), "{fault}: {op}");
        if fault == "mismatch" {
            w.wait_value(
                r["id"].as_str().unwrap(),
                component(&r, "color_xy"),
                "color_x",
                json!(0.0),
            )
            .await;
            w.wait_value(
                r["id"].as_str().unwrap(),
                component(&r, "color_xy"),
                "color_y",
                json!(0.25),
            )
            .await;
        }
        assert_eq!(
            w.submit(&req).await["operation_id"],
            admitted["operation_id"]
        );
    }
}
#[tokio::test]
async fn native_color_sentinels_are_unknown_and_malformed_reports_preserve_previous_readings() {
    let w = World::start_extra(
        false,
        &["--color-capabilities", "25", "--invalid-standard-values"],
    )
    .await;
    let r = w.get("/api/v1/resources").await["items"][0].clone();
    let ids = r["components"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["key"].as_str().unwrap().starts_with("color_"))
        .map(|c| c["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    let state = w
        .get(&format!(
            "/api/v1/resources/{}/state",
            r["id"].as_str().unwrap()
        ))
        .await;
    let readings = state["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| {
            ids.iter()
                .any(|id| v["path"].as_str().unwrap().starts_with(id))
        })
        .collect::<Vec<_>>();
    assert_eq!(readings.len(), 6);
    for reading in readings {
        assert_eq!(reading["observation"]["quality"], "unknown");
        assert!(reading["observation"]["value"].is_null());
    }
    for fault in ["wrong-value-type", "out-of-range"] {
        let w = World::start_extra(
            false,
            &["--color-capabilities", "25", "--color-command-mode", fault],
        )
        .await;
        let r = w.get("/api/v1/resources").await["items"][0].clone();
        let rid = r["id"].as_str().unwrap();
        let xy = component(&r, "color_xy");
        let before = w.get(&format!("/api/v1/resources/{rid}/state")).await;
        assert_eq!(
            w.execute("component", xy, "color.xy.set", json!({"x":0.5,"y":0.25}))
                .await["status"],
            "succeeded"
        );
        tokio::time::sleep(Wait::from_millis(150)).await;
        let after = w.get(&format!("/api/v1/resources/{rid}/state")).await;
        for property in ["color_x", "color_y"] {
            let path = format!("{xy}/{property}");
            let reading = |v: &Value| {
                v["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|v| v["path"] == path)
                    .unwrap()["observation"]
                    .clone()
            };
            assert_eq!(reading(&before), reading(&after), "{fault}");
        }
    }
}
