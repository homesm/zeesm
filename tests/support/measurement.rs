use super::*;

fn component_id(resource: &Value, key: &str) -> String {
    resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == key)
        .unwrap_or_else(|| panic!("missing component {key}: {resource}"))["id"]
        .as_str()
        .unwrap()
        .to_owned()
}
/// Wait up to `seconds` until the component's property reads `expected`.
async fn observed(
    w: &World,
    resource: &str,
    component: &str,
    property: &str,
    expected: Value,
    seconds: u64,
) {
    let path = format!("{component}/{property}");
    let mut last = Value::Null;
    for _ in 0..seconds * 4 {
        let state = w
            .get(&format!("/api/v1/resources/{resource}/state?limit=200"))
            .await;
        last = state["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["path"] == path.as_str())
            .map(|i| i["observation"]["value"].clone())
            .unwrap_or(Value::Null);
        let close = matches!((last.as_f64(), expected.as_f64()), (Some(a), Some(b)) if (a - b).abs() < 1e-6);
        if close || last == expected {
            return;
        }
        tokio::time::sleep(Wait::from_millis(250)).await;
    }
    panic!("{property}: expected {expected}, last {last}");
}
fn report(file: &std::path::Path, entries: &[(u16, u16, Value)]) {
    let entries = entries
        .iter()
        .map(|(cluster, attribute, value)| {
            json!({"endpoint":1,"cluster":cluster,"attribute":attribute,"value":value})
        })
        .collect::<Vec<_>>();
    std::fs::write(file, Value::Array(entries).to_string()).unwrap();
}

#[tokio::test]
async fn meter_readings_use_the_device_factors_and_the_model_constants() {
    // A TS011F plug: upstream forces energy divisor 100 and current divisor 1000 whatever
    // the device reports; voltage keeps the device's own divisor.
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    std::fs::write(&attributes, "[]").unwrap();
    let w = World::start_extra(
        false,
        0,
        1,
        0,
        false,
        &[
            "--identity",
            "_TZ3000_abcdefgh:TS011F",
            "--extra-clusters",
            "0702,0b04",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let metering = component_id(&resource, "metering");
    let electrical = component_id(&resource, "electrical");
    report(
        &attributes,
        &[
            (0x0702, 0x0301, json!(1)),
            (0x0702, 0x0302, json!(1000)),
            (0x0b04, 0x0600, json!(1)),
            (0x0b04, 0x0601, json!(10)),
            (0x0b04, 0x0602, json!(1)),
            (0x0b04, 0x0603, json!(1)),
        ],
    );
    observed(&w, &id, &metering, "divisor", json!(1000), 25).await;
    observed(&w, &id, &electrical, "ac_current_divisor", json!(1), 25).await;
    report(
        &attributes,
        &[
            (0x0702, 0x0000, json!(12345)),
            (0x0702, 0x0400, json!(1)),
            (0x0b04, 0x0505, json!(2301)),
            (0x0b04, 0x0508, json!(250)),
        ],
    );
    observed(&w, &id, &metering, "summation_delivered", json!(123.45), 25).await;
    observed(&w, &id, &metering, "instantaneous_demand", json!(10.0), 25).await;
    observed(&w, &id, &electrical, "rms_voltage", json!(230.1), 25).await;
    observed(&w, &id, &electrical, "rms_current", json!(0.25), 25).await;
}

#[tokio::test]
async fn meters_without_model_constants_use_their_own_factors() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    std::fs::write(&attributes, "[]").unwrap();
    let w = World::start_extra(
        false,
        0,
        1,
        0,
        false,
        &[
            "--extra-clusters",
            "0702,0b04",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let metering = component_id(&resource, "metering");
    let electrical = component_id(&resource, "electrical");
    report(
        &attributes,
        &[
            (0x0702, 0x0301, json!(1)),
            (0x0702, 0x0302, json!(1000)),
            (0x0b04, 0x0604, json!(1)),
            (0x0b04, 0x0605, json!(10)),
        ],
    );
    observed(&w, &id, &metering, "divisor", json!(1000), 25).await;
    observed(&w, &id, &electrical, "ac_power_divisor", json!(10), 25).await;
    report(
        &attributes,
        &[
            (0x0702, 0x0000, json!(5000)),
            (0x0702, 0x0400, json!(2)),
            (0x0b04, 0x050b, json!(155)),
            // No voltage factors: the value stays as reported.
            (0x0b04, 0x0505, json!(230)),
        ],
    );
    observed(&w, &id, &metering, "summation_delivered", json!(5.0), 25).await;
    observed(&w, &id, &metering, "instantaneous_demand", json!(2.0), 25).await;
    observed(&w, &id, &electrical, "active_power", json!(15.5), 25).await;
    observed(&w, &id, &electrical, "rms_voltage", json!(230.0), 25).await;
}

#[tokio::test]
async fn setup_reads_meter_factors_before_it_configures_their_reporting() {
    // The first reports that configuring reporting sets off are then scaled.
    let mut w = World::start_extra(false, 0, 1, 0, false, &["--extra-clusters", "0702,0b04"]).await;
    super::device_setup_tests::enable_setup(&mut w).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    for key in ["metering", "electrical"] {
        let component = component_id(&resource, key);
        let mut operations = vec![];
        for _ in 0..150 {
            operations = w.get("/api/v1/operations?limit=250").await["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|o| o["target"]["id"] == component.as_str())
                .cloned()
                .collect::<Vec<_>>();
            let settled = operations
                .iter()
                .filter(|o| o["action"] == "reporting.configure" && o["status"] == "succeeded")
                .count();
            if settled >= 2 {
                break;
            }
            tokio::time::sleep(Wait::from_millis(200)).await;
        }
        let read = operations
            .iter()
            .find(|o| o["action"] == "zcl.read")
            .unwrap_or_else(|| panic!("{key}: no factor read in {operations:#?}"));
        assert_eq!(read["status"], "succeeded", "{read}");
        let at = |o: &Value, field: &str| {
            chrono::DateTime::parse_from_rfc3339(o[field].as_str().unwrap()).unwrap()
        };
        let first_report = operations
            .iter()
            .filter(|o| o["action"] == "reporting.configure")
            .map(|o| at(o, "created_at"))
            .min()
            .unwrap_or_else(|| panic!("{key}: no reporting in {operations:#?}"));
        // The read finished before the first reporting configuration was admitted.
        assert!(
            at(read, "updated_at") <= first_report,
            "{key}: {read} after {first_report}"
        );
    }
}

#[tokio::test]
async fn plugs_that_do_not_report_have_their_measurements_read_every_minute() {
    // TS011F_plug_3 (application version 160): voltage, current, power and energy by polling.
    let w = World::start_extra(
        false,
        0,
        1,
        0,
        false,
        &[
            "--identity",
            "_TZ3000_abcdefgh:TS011F",
            "--application-version",
            "160",
            "--extra-clusters",
            "0702,0b04",
        ],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let metering = component_id(&resource, "metering");
    let electrical = component_id(&resource, "electrical");
    // Nothing reports these attributes: only a poll read observes them (the emulator answers
    // unset attributes with 0). The first maintenance tick after start may be 30 s away.
    observed(&w, &id, &electrical, "rms_voltage", json!(0.0), 75).await;
    observed(&w, &id, &electrical, "active_power", json!(0.0), 15).await;
    observed(&w, &id, &metering, "summation_delivered", json!(0.0), 15).await;
}

#[tokio::test]
async fn ikea_firmware_before_2_4_reports_whole_battery_percent() {
    for (firmware, expected) in [("2.3.075", 80.0), ("2.4.5", 40.0)] {
        let w = World::start_extra(
            false,
            0,
            1,
            0,
            false,
            &[
                "--identity",
                "IKEA of Sweden:TRADFRI remote control",
                "--firmware",
                firmware,
                "--battery-levels",
                "80",
            ],
        )
        .await;
        let resource = w.get("/api/v1/resources").await["items"][0].clone();
        let id = resource["id"].as_str().unwrap().to_owned();
        let battery = component_id(&resource, "battery");
        observed(&w, &id, &battery, "battery", json!(expected), 25).await;
    }
}

#[tokio::test]
async fn voltage_only_batteries_get_the_model_percentage() {
    // A TS0203 contact sensor: upstream's `3V_1500_2800` curve; the device has no Battery
    // Percentage Remaining.
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    std::fs::write(&attributes, "[]").unwrap();
    let w = World::start_extra(
        false,
        0,
        1,
        0,
        false,
        &[
            "--identity",
            "_TZ3000_test0000:TS0203",
            "--extra-clusters",
            "0001",
            "--unsupported-attributes",
            "0001:0021",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let battery = component_id(&resource, "battery");
    report(&attributes, &[(0x0001, 0x0020, json!(25))]);
    observed(&w, &id, &battery, "battery", json!(87.0), 25).await;
    report(&attributes, &[(0x0001, 0x0020, json!(29))]);
    observed(&w, &id, &battery, "battery", json!(100.0), 25).await;
}

#[tokio::test]
async fn tuya_plugs_hold_back_zero_readings() {
    // TS011F_plug_1 (tuya.fz.TS011F_electrical_measurement): a zero voltage, current or power
    // waits 11 s and is dropped when another reading arrives first; a held current of zero
    // also zeroes the power, and while the switch is off the power reads zero.
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    std::fs::write(&attributes, "[]").unwrap();
    let w = World::start_extra(
        false,
        0,
        1,
        0,
        false,
        &[
            "--identity",
            "_TZ3000_abcdefgh:TS011F",
            "--extra-clusters",
            "0b04",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let electrical = component_id(&resource, "electrical");
    let output = component_id(&resource, "output");
    let on = execute(&w, "component", &output, "switch.set", json!({"on":true})).await;
    assert_eq!(on["status"], "succeeded", "{on}");
    observed(&w, &id, &output, "on", json!(true), 10).await;
    report(&attributes, &[(0x0b04, 0x050b, json!(25))]);
    observed(&w, &id, &electrical, "active_power", json!(25.0), 10).await;
    // A zero power is held; a reading within the hold replaces it, so it never shows.
    report(&attributes, &[(0x0b04, 0x050b, json!(0))]);
    tokio::time::sleep(Wait::from_secs(3)).await;
    observed(&w, &id, &electrical, "active_power", json!(25.0), 1).await;
    report(&attributes, &[(0x0b04, 0x050b, json!(30))]);
    observed(&w, &id, &electrical, "active_power", json!(30.0), 10).await;
    tokio::time::sleep(Wait::from_secs(10)).await;
    observed(&w, &id, &electrical, "active_power", json!(30.0), 1).await;
    // A zero current that stays shows after the hold, with zero power.
    report(&attributes, &[(0x0b04, 0x0508, json!(0))]);
    observed(&w, &id, &electrical, "rms_current", json!(0.0), 20).await;
    observed(&w, &id, &electrical, "active_power", json!(0.0), 1).await;
    // While the switch is off, any reading zeroes the power at once.
    report(&attributes, &[(0x0b04, 0x050b, json!(40))]);
    observed(&w, &id, &electrical, "active_power", json!(40.0), 10).await;
    let off = execute(&w, "component", &output, "switch.set", json!({"on":false})).await;
    assert_eq!(off["status"], "succeeded", "{off}");
    observed(&w, &id, &output, "on", json!(false), 10).await;
    report(&attributes, &[(0x0b04, 0x0505, json!(2301))]);
    observed(&w, &id, &electrical, "active_power", json!(0.0), 10).await;
}
