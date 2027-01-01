use super::*;
use zeesm::vendor::{Attribute, AttributeExt, Conv};

fn reported(a: &Attribute) -> Value {
    match a.conv {
        Conv::Lookup(values) => json!(values[0].1),
        Conv::Binary((_, on), _) if a.kind == 0x10 => json!(on != 0),
        Conv::Binary((_, on), _) => json!(on),
        Conv::Numeric(_) | Conv::Metered => json!(42),
        // Bits 0 and 2 set.
        Conv::Flags(_) => json!(5),
        Conv::Frames(..) => json!({"hex":""}),
        Conv::Steps(options) => {
            options
                .iter()
                .find_map(|(_, read, _)| *read)
                .map_or(json!(0), |v| {
                    if a.kind == 0x10 {
                        json!(v != 0)
                    } else {
                        json!(v)
                    }
                })
        }
        // Zones 0-3 set.
        Conv::Bits(prefix, _) | Conv::Reach(prefix, ..) => json!({"hex":format!("{prefix}0f0000")}),
        // 22:00 to 07:00.
        Conv::Clock(_) => json!(u32::from_le_bytes([22, 0, 7, 0])),
        Conv::Colors(_) => json!({"hex":""}),
        Conv::Segments(_) | Conv::Strip(_) => json!({"hex":""}),
        // Target 22.5 °C, current 21 °C, warm, medium fan, swing on.
        Conv::Bath(_) => json!(
            ((2250u64 << 48) | (2100 << 32) | (0x10 << 24) | (0x1c << 16) | 0xfffe).to_string()
        ),
        Conv::Minutes(_) => json!((420u32 << 16) | 1320),
        Conv::Message(..) => json!({"hex":""}),
        Conv::Label(_) => json!({"hex":"024c616d70"}),
        Conv::Frame(0) => json!(2),
        Conv::Frame(8) | Conv::Frame(10) => json!(1),
        // Weekdays 08:00 24 °C, 18:00 17 °C, 23:00 22 °C, 08:00 22 °C.
        Conv::Frame(11) => {
            json!({"hex":"043e01e000000960 0438000006a4 056400000898 81e000000898".replace(' ', "")})
        }
        Conv::Running => json!(35.5),
        Conv::Frame(_) => {
            json!({"hex":"aa711f4400000541 1c0844 11 50305f4d315f5432322e355f53325f4430".replace(' ', "")})
        }
        Conv::Ntc(false) => json!(10_000),
        Conv::Ntc(true) => json!(3950.0),
        // A fan speed of 2 (fan mode units); 30 µg/m³ of PM2.5; a filter run for a year.
        Conv::Purifier(zeesm::vendor::PURIFIER_SPEED) => json!(15),
        Conv::Purifier(zeesm::vendor::PURIFIER_FILTER) => json!(525_600),
        Conv::Purifier(_) => json!(30),
        Conv::Command(c) => c.values.first().map_or(json!(42), |(_, v)| json!(v)),
        // Minimum brightness 10 with the low byte the device keeps at 0xFF.
        Conv::HighByte => json!(0x0aff),
        // Every endpoint's inching enabled for 30 s: state 1 for endpoint 1, 2^(n-1) + 1 after.
        Conv::Inching(..) => json!(["AQAe", "AwAe", "BQAe", "CQAe", "EQAe", "IQAe"].concat()),
        // Version 1.4.2 (or 142 read as digits).
        Conv::Version(_) => json!({"hex":"010402"}),
        // Candeo: 4 + 10 × 4.66 is level 10.
        Conv::Affine(scale, offset, ..) => json!((offset + 10.0 * scale).round()),
        // Bits 0 and 2 set: outlets 1 and 3 detached.
        Conv::MaskBit(..) => json!(5),
        // Never reported.
        Conv::Ewelink(..) => Value::Null,
        // At the threshold: the state it names.
        Conv::AtLeast(threshold, ..) => json!(threshold),
        Conv::Sentinel(..) => json!(42),
        // 07:30.
        Conv::DayTime => json!(27_000),
        // Write-only, or a press the press component decodes.
        Conv::Rgb | Conv::LocalTime | Conv::Press => Value::Null,
    }
}
fn written(a: &Attribute) -> Value {
    match a.conv {
        Conv::Lookup(values) => json!(values[values.len() - 1].0),
        Conv::Binary(_, (off, _)) if off == "true" => json!(true),
        Conv::Binary(_, (off, _)) if off == "false" => json!(false),
        Conv::Binary(_, (off, _)) => json!(off),
        Conv::Numeric(_) | Conv::Metered => json!(3),
        Conv::Flags(_) => unreachable!("status bitmaps are read-only"),
        Conv::Frames(..) => json!(true),
        Conv::Steps(options) => json!(
            options
                .iter()
                .find(|(_, _, writes)| !writes.is_empty())
                .unwrap()
                .0
        ),
        Conv::Bits(..) => json!(4095),
        Conv::Reach(..) => json!(1.5),
        Conv::Clock(true) => json!("06:30"),
        Conv::Clock(false) => json!("23:15"),
        Conv::Colors(_) => json!("#ff0000,#00ff00"),
        Conv::Segments(_) | Conv::Strip(false) => json!("1-2=#ff0000"),
        Conv::Strip(true) => json!("odd"),
        Conv::Bath(0) => json!(30),
        Conv::Bath(2) => json!("dry"),
        Conv::Bath(3) => json!("fan_only"),
        Conv::Bath(6) => json!("high"),
        Conv::Bath(_) => json!("off"),
        Conv::Minutes(_) => json!("06:15"),
        Conv::Message(_, zeesm::vendor::MESSAGE_SCHEDULE, _) => json!("everyday 07:00 1"),
        Conv::Message(_, _, values) if !values.is_empty() => match values[values.len() - 1].0.get()
        {
            "true" => json!(true),
            "false" => json!(false),
            name => json!(name),
        },
        Conv::Message(..) => json!(3),
        Conv::Label(false) => json!(4),
        Conv::Label(true) => json!("Fan"),
        Conv::Frame(0) => json!("internal"),
        // Binding keeps the external source the next setting needs.
        Conv::Frame(8) | Conv::Frame(10) => json!("external"),
        Conv::Frame(11) => json!("mon|8:00,24.0|18:00,17.0|23:00,22.0|8:00,22.0"),
        Conv::Frame(9) => json!(20),
        Conv::Frame(3) => json!("OFF"),
        Conv::Frame(4) => json!("cool"),
        Conv::Frame(5) => json!(20),
        Conv::Frame(6) => json!("low"),
        Conv::Frame(_) => json!(1),
        Conv::Running => unreachable!("read-only"),
        Conv::Ntc(false) => json!(47),
        Conv::Ntc(true) => json!(3435),
        Conv::Purifier(zeesm::vendor::PURIFIER_STATE) => json!("ON"),
        Conv::Purifier(_) => unreachable!("read-only"),
        Conv::Command(c) => match c.values.last().map(|(n, _)| n.get()) {
            Some("true") => json!(true),
            Some("false") => json!(false),
            Some(name) => json!(name),
            None => json!(3),
        },
        Conv::HighByte => json!(20),
        Conv::Version(_) => unreachable!("read-only"),
        Conv::Affine(..) => json!(25),
        Conv::Inching(_, false) => json!("DISABLE"),
        Conv::Inching(_, true) => json!(45),
        // Outlet 2 attached, so the written value differs from the reported one for every bit
        // but the reported bit 0.
        Conv::MaskBit(bit, on, off) => json!(if bit == 0 { off.get() } else { on.get() }),
        Conv::Ewelink(zeesm::vendor::EWELINK_CONTROL, ..) => json!("ENABLE"),
        Conv::Ewelink(zeesm::vendor::EWELINK_MODE, ..) => json!("OFF"),
        Conv::Ewelink(..) => json!(2.5),
        // The named raw value round-trips as its name.
        Conv::Sentinel(_, _, name) => json!(name.get()),
        Conv::Rgb => json!("#102030"),
        Conv::LocalTime => json!(12345),
        Conv::DayTime => json!("22:15"),
        Conv::AtLeast(..) | Conv::Press => unreachable!("read-only"),
    }
}
/// Whether a written value reads back: frames and choices the device does not report are
/// write-only.
fn reads_back(a: &Attribute) -> bool {
    if !a.read {
        return false;
    }
    match a.conv {
        // The packed state writes leave the other fields all ones; the emulator stores the
        // written word, which does not read back as the written field alone.
        Conv::Frames(..)
        | Conv::Colors(_)
        | Conv::Segments(_)
        | Conv::Strip(_)
        | Conv::Bath(_)
        | Conv::Frame(_)
        | Conv::Message(..) => false,
        Conv::Steps(options) => options
            .iter()
            .find(|(_, _, writes)| !writes.is_empty())
            .is_some_and(|(_, read, _)| read.is_some()),
        // Commands without an attribute are write-only.
        Conv::Command(c) => c.read,
        Conv::Ewelink(..) => false,
        _ => true,
    }
}
async fn state(w: &World, resource: &str, component: &str, property: &str, expected: &Value) {
    let path = format!("{component}/{property}");
    let mut last = Value::Null;
    for _ in 0..100 {
        let s = w
            .get(&format!("/api/v1/resources/{resource}/state?limit=200"))
            .await;
        last = s["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["path"] == path.as_str())
            .map(|i| i["observation"]["value"].clone())
            .unwrap_or(Value::Null);
        let close = matches!((last.as_f64(), expected.as_f64()), (Some(a), Some(b)) if (a - b).abs() < 1e-6);
        if close || &last == expected {
            return;
        }
        tokio::time::sleep(Wait::from_millis(250)).await;
    }
    panic!("{property}: expected {expected}, last {last}");
}
/// Wait until every `(property, expected)` holds, reading the state once per poll.
async fn states(w: &World, resource: &str, component: &str, expected: &[(&str, Value)]) {
    let mut missing = vec![];
    for _ in 0..60 {
        let s = w
            .get(&format!("/api/v1/resources/{resource}/state?limit=200"))
            .await;
        missing = expected
            .iter()
            .filter(|(property, value)| {
                let path = format!("{component}/{property}");
                let last = s["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|i| i["path"] == path.as_str())
                    .map(|i| i["observation"]["value"].clone())
                    .unwrap_or(Value::Null);
                let close = matches!((last.as_f64(), value.as_f64()), (Some(a), Some(b)) if (a - b).abs() < 1e-6);
                !(close || &last == value)
            })
            .map(|(property, value)| format!("{property}={value}"))
            .collect::<Vec<_>>();
        if missing.is_empty() {
            return;
        }
        tokio::time::sleep(Wait::from_millis(250)).await;
    }
    panic!("never observed {missing:?}");
}

#[tokio::test]
async fn sampled_manufacturer_attribute_devices_and_lumi_heartbeats_round_trip() {
    let devices = zeesm::vendor::devices();
    let candidates = zeesm::vendor::fingerprints()
        .iter()
        .filter(|(_, _, i)| devices[*i as usize].attributes.iter().any(|a| a.write))
        .collect::<Vec<_>>();
    // Deterministic pseudo-random sample, reproducible from the seed.
    let mut seed = 0x5eed_u64;
    let mut sample = vec![];
    while sample.len() < 3 {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let pick = candidates[(seed >> 33) as usize % candidates.len()];
        if !sample
            .iter()
            .any(|(_, _, i): &&(zeesm::vendor::Str, zeesm::vendor::Str, u16)| *i == pick.2)
        {
            sample.push(pick);
        }
    }
    // Always include one Aqara device for the heartbeat, and one with per-endpoint settings.
    if let Some(lumi) = candidates
        .iter()
        .find(|(model, ..)| model.starts_with("lumi."))
        && !sample.iter().any(|(_, _, i)| *i == lumi.2)
    {
        sample.push(lumi);
    }
    if let Some(scoped) = candidates.iter().find(|(_, _, i)| {
        devices[*i as usize]
            .attributes
            .iter()
            .any(|a| a.endpoint.is_some_and(|e| e != 1))
    }) && !sample.iter().any(|(_, _, i)| *i == scoped.2)
    {
        sample.push(scoped);
    }
    // And one device of each conversion that device-file settings use: values with an off
    // name, times of day, colours and states from a threshold.
    for family in [
        (|a: &Attribute| matches!(a.conv, Conv::Sentinel(..))) as fn(&Attribute) -> bool,
        |a| matches!(a.conv, Conv::DayTime),
        |a| matches!(a.conv, Conv::Rgb),
        |a| matches!(a.conv, Conv::AtLeast(..)) && !zeesm::vendor::standard(a),
    ] {
        if let Some(pick) = candidates
            .iter()
            .find(|(_, _, i)| devices[*i as usize].attributes.iter().any(family))
            && !sample.iter().any(|(_, _, i)| *i == pick.2)
        {
            sample.push(pick);
        }
    }
    for (model, manufacturer, index) in sample {
        round_trip(model.get(), manufacturer.get(), &devices[*index as usize]).await;
    }
}

/// One emulated device of a manufacturer table entry: every mapped attribute reported and
/// decoded, every setting written and, where the device reports it, read back.
async fn round_trip(model: &str, manufacturer: &str, device: &zeesm::vendor::Device) {
    {
        eprintln!(
            "sampled manufacturer device {} {} ({model}, {manufacturer})",
            device.vendor, device.model
        );
        let identity = format!(
            "{}:{model}",
            if manufacturer.is_empty() {
                "zeesm emulator"
            } else {
                manufacturer
            }
        );
        let clusters = device
            .attributes
            .iter()
            .map(|a| format!("{:04x}", a.cluster))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(",");
        let endpoint = |a: &Attribute| a.endpoint.unwrap_or(1);
        let extra = device
            .attributes
            .iter()
            .map(endpoint)
            .filter(|e| *e != 1)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let simulation = tempfile::tempdir().unwrap();
        let attributes = simulation.path().join("attributes.json");
        std::fs::write(&attributes, "[]").unwrap();
        let mut arguments = vec![
            "--identity",
            &identity,
            "--extra-clusters",
            &clusters,
            "--attribute-file",
            attributes.to_str().unwrap(),
        ];
        if !extra.is_empty() {
            arguments.extend(["--extra-endpoints", &extra]);
        }
        let w = World::start_extra(false, 0, 1, 0, false, &arguments).await;
        let resource = w.get("/api/v1/resources").await["items"][0].clone();
        assert_eq!(
            resource["profile_id"],
            format!("vendor.{}", device.key),
            "{resource}"
        );
        let id = resource["id"].as_str().unwrap().to_owned();
        let component = resource["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["key"] == "vendor")
            .unwrap_or_else(|| panic!("{resource}"))["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let read = execute(&w, "component", &component, "vendor.read", json!({})).await;
        assert_eq!(read["status"], "succeeded", "{read}");

        // Reports of every mapped attribute, plus a Lumi heartbeat for Aqara devices.
        // Definitions may read one wire attribute as several properties; the device reports
        // it once, with the first definition's value.
        let wire = |a: &Attribute| (endpoint(a), a.cluster, a.attribute);
        let first = |a: &Attribute| {
            device
                .attributes
                .iter()
                .find(|b| wire(b) == wire(a))
                .unwrap()
        };
        let raw = |a: &Attribute| reported(first(a));
        let setting = |a: &&Attribute| !zeesm::vendor::standard(a);
        let mut values = device
            .attributes
            .iter()
            .filter(setting)
            .filter(|a| zeesm::vendor::readable(a) && std::ptr::eq(*a, first(a)))
            .map(|a| json!({"endpoint":endpoint(a),"cluster":a.cluster,"attribute":a.attribute,"value":reported(a)}))
            .collect::<Vec<_>>();
        let lumi = model.starts_with("lumi.");
        if lumi {
            // Tag 1: 3005 mV; tag 5: 7 power-ups.
            values.push(json!({"endpoint":1,"cluster":0xfcc0,"attribute":0x00f7,"value":{"hex":"0121bd0b05210700"}}));
        }
        std::fs::write(&attributes, json!(values).to_string()).unwrap();
        let mut expected = device
            .attributes
            .iter()
            .filter(setting)
            .filter_map(|a| Some((a.name.get(), a.decode(&raw(a))?)))
            .collect::<Vec<_>>();
        if lumi && !device.attributes.iter().any(|a| a.name == "voltage") {
            expected.push(("voltage", json!(3005)));
            expected.push(("power_outage_count", json!(6)));
        }
        states(&w, &id, &component, &expected).await;

        for a in device.attributes.iter().filter(setting).filter(|a| a.write) {
            let value = written(a);
            // A SONOFF channel's inching fields are written together, with its flag.
            let arguments = match a.conv {
                Conv::Ewelink(zeesm::vendor::EWELINK_CONTROL, channel, _) => device
                    .attributes
                    .iter()
                    .filter(|b| matches!(b.conv, Conv::Ewelink(_, c, _) if c == channel))
                    .map(|b| (b.name.get().to_owned(), written(b)))
                    .collect::<serde_json::Map<_, _>>()
                    .into(),
                Conv::Ewelink(..) => continue,
                _ => json!({a.name: value}),
            };
            let done = execute(&w, "component", &component, "vendor.set", arguments).await;
            assert_eq!(done["status"], "succeeded", "{}: {done}", a.name);
            if reads_back(a) {
                state(&w, &id, &component, a.name.get(), &value).await;
            }
        }
        let refused = w
            .submit(&request(
                "component",
                &component,
                "vendor.set",
                json!({"not_a_setting": 1}),
            ))
            .await;
        assert!(matches!(refused.status().as_u16(), 400 | 422));
    }
}

/// Tuya on/off and light settings (tools/zcl/tuya_settings.py), Tuya legacy converters and
/// manufacturer-name predicates: a seeded sample of their table entries across the families,
/// plus one each with a command setting, inching records and per-endpoint settings.
#[tokio::test]
async fn sampled_tuya_settings_devices_round_trip() {
    let devices = zeesm::vendor::devices();
    let tuya = |d: &zeesm::vendor::Device| {
        d.attributes.iter().any(|a| {
            matches!(
                a.conv,
                Conv::Command(_) | Conv::HighByte | Conv::Inching(..)
            ) || a.cluster == 0xe001
                || (a.cluster == 0x0006 && matches!(a.attribute, 0x5000 | 0x8000..=0x8004))
        })
    };
    let candidates = zeesm::vendor::fingerprints()
        .iter()
        .filter(|(_, _, i)| tuya(&devices[*i as usize]))
        .collect::<Vec<_>>();
    assert!(
        candidates.len() > 300,
        "{} Tuya setting fingerprints",
        candidates.len()
    );
    // Deterministic pseudo-random sample, reproducible from the seed (recorded in the
    // evidence).
    let mut seed = 0x7475_7961_u64;
    let mut sample: Vec<&(zeesm::vendor::Str, zeesm::vendor::Str, u16)> = vec![];
    while sample.len() < 4 {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let pick = candidates[(seed >> 33) as usize % candidates.len()];
        if !sample.iter().any(|(_, _, i)| *i == pick.2) {
            sample.push(pick);
        }
    }
    let kinds: [&dyn Fn(&Attribute) -> bool; 3] = [
        &|a| matches!(a.conv, Conv::Command(c) if !c.read),
        &|a| matches!(a.conv, Conv::Inching(..)),
        &|a| a.endpoint.is_some_and(|e| e != 1),
    ];
    for kind in kinds {
        if !sample
            .iter()
            .any(|(_, _, i)| devices[*i as usize].attributes.iter().any(kind))
            && let Some(pick) = candidates
                .iter()
                .find(|(_, _, i)| devices[*i as usize].attributes.iter().any(kind))
        {
            sample.push(pick);
        }
    }
    for (model, manufacturer, index) in sample {
        round_trip(model.get(), manufacturer.get(), &devices[*index as usize]).await;
    }
}

#[tokio::test]
async fn manufacturer_attributes_get_the_reporting_their_definition_configures() {
    // IKEA VINDSTYRKA: VOC index on manufacturer cluster 0xFC7E (IKEA code 0x117C), reported
    // every 60-120 s; a floating-point attribute takes a zero change threshold.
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
            "IKEA of Sweden:VINDSTYRKA",
            "--extra-clusters",
            "fc7e",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    super::device_setup_tests::enable_setup(&mut w).await;
    let mut configured = None;
    for _ in 0..80 {
        configured = w.get("/api/v1/operations?limit=250").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| {
                o["action"] == "reporting.configure"
                    && o["result"]["attribute"] == 0
                    && o["result"]["cluster"] == 0xfc7e
            })
            .cloned();
        if configured
            .as_ref()
            .is_some_and(|o| o["status"] == "succeeded")
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    let op = configured.expect("no VOC index reporting configuration");
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["property"], "voc_index", "{op}");
    // The manufacturer cluster was bound to the coordinator before its reporting, as
    // upstream's setupAttributes binds it.
    let bound = w.get("/api/v1/bindings").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["cluster"] == 0xfc7e)
        .cloned()
        .unwrap_or(Value::Null);
    assert_eq!(bound["status"], "confirmed", "{bound}");
    assert_eq!(bound["origin"], "device_setup", "{bound}");
    assert_eq!(
        bound["destination"],
        json!({"kind":"network","id":NETWORK}),
        "{bound}"
    );
    assert_eq!(
        op["result"]["configuration"]["minimum_interval_s"], 60,
        "{op}"
    );
    assert_eq!(
        op["result"]["configuration"]["maximum_interval_s"], 120,
        "{op}"
    );
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let component = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "vendor")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0xfc7e,"attribute":0,"value":142.0}]).to_string(),
    )
    .unwrap();
    state(
        &w,
        resource["id"].as_str().unwrap(),
        &component,
        "voc_index",
        &json!(142.0),
    )
    .await;
}

#[tokio::test]
async fn starkvind_air_purifier_reports_and_takes_its_fan_settings() {
    // IKEA STARKVIND: cluster 0xFC7D (IKEA code 0x117C), fan mode 0 off, 1 auto, 10-50 the
    // speeds 1-9; air quality from the PM2.5 reading; the filter is due after six months.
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
            "IKEA of Sweden:STARKVIND Air purifier",
            "--extra-clusters",
            "fc7d",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    super::device_setup_tests::enable_setup(&mut w).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    assert_eq!(resource["profile_id"], "vendor.ikea_e2007", "{resource}");
    let id = resource["id"].as_str().unwrap().to_owned();
    let vendor = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "vendor")
        .unwrap_or_else(|| panic!("{resource}"))
        .clone();
    let component = vendor["id"].as_str().unwrap().to_owned();
    let properties = &vendor["capabilities"][0]["properties"];
    assert_eq!(
        properties["fan_mode"]["enum"],
        json!(["off", "auto", "1", "2", "3", "4", "5", "6", "7", "8", "9"])
    );
    assert_eq!(properties["fan_state"]["access"], "read_write");
    assert_eq!(properties["air_quality"]["access"], "read");
    let report = |entries: Value| std::fs::write(&attributes, entries.to_string()).unwrap();
    let wire = |attribute: u16, value: Value| json!({"endpoint":1,"cluster":0xfc7d,"attribute":attribute,"value":value});
    report(json!([
        wire(0x0006, json!(20)),
        wire(0x0007, json!(20)),
        wire(0x0004, json!(30)),
        wire(0x0000, json!(259_200)),
        wire(0x0003, json!(false)),
        wire(0x0005, json!(true)),
        wire(0x0008, json!(1_000_000)),
    ]));
    states(
        &w,
        &id,
        &component,
        &[
            ("fan_mode", json!("3")),
            ("fan_state", json!("ON")),
            ("fan_speed", json!(3.0)),
            ("pm25", json!(30)),
            ("air_quality", json!("poor")),
            ("filter_age", json!(259_200)),
            ("replace_filter", json!(true)),
            ("led_enable", json!(true)),
            ("child_lock", json!("LOCK")),
            ("device_age", json!(1_000_000)),
        ],
    )
    .await;
    // An unknown PM2.5 reading is no number; a stopped fan reads as off.
    report(json!([
        wire(0x0004, json!(65535)),
        wire(0x0006, json!(0)),
        wire(0x0007, json!(0)),
        wire(0x0000, json!(10))
    ]));
    states(
        &w,
        &id,
        &component,
        &[
            ("pm25", Value::Null),
            ("air_quality", json!("unknown")),
            ("fan_state", json!("OFF")),
            ("fan_mode", json!("off")),
            ("fan_speed", json!(0.0)),
            ("replace_filter", json!(false)),
        ],
    )
    .await;
    // Switching on starts auto mode; a speed is a fan mode; readings are not settable.
    let set = |name: &str, value: Value| {
        execute(
            &w,
            "component",
            &component,
            "vendor.set",
            json!({name: value}),
        )
    };
    let done = set("fan_state", json!("ON")).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    states(
        &w,
        &id,
        &component,
        &[("fan_mode", json!("auto")), ("fan_state", json!("ON"))],
    )
    .await;
    let done = set("fan_mode", json!("9")).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    states(&w, &id, &component, &[("fan_mode", json!("9"))]).await;
    for (name, value) in [("pm25", json!(5)), ("fan_state", json!("auto"))] {
        let mut body = request("component", &component, "vendor.set", json!({name: value}));
        body["timeout_ms"] = json!(5000);
        let response = w.submit(&body).await;
        assert_eq!(response.status(), 422, "{name}");
    }
    // Setup binds the purifier cluster and configures the reporting upstream sets up.
    let mut reports = vec![];
    for _ in 0..100 {
        reports = w.get("/api/v1/operations?limit=250").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| {
                o["action"] == "reporting.configure"
                    && o["result"]["cluster"] == 0xfc7d
                    && o["status"] == "succeeded"
            })
            .map(|o| o["result"]["property"].clone())
            .collect::<Vec<_>>();
        if reports.len() == 4 {
            break;
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    reports.sort_by_key(|p| p.to_string());
    assert_eq!(
        reports,
        [
            json!("fan_mode"),
            json!("fan_speed"),
            json!("filter_age"),
            json!("pm25")
        ]
    );
    let bound = w.get("/api/v1/bindings").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b["cluster"] == 0xfc7d && b["status"] == "confirmed");
    assert!(bound);
}

#[tokio::test]
async fn hand_transcribed_vendor_settings_read_write_and_decode() {
    // Sunricher dimmer: external switch type and minimum PWM on Basic with code 0x1224;
    // SONOFF relay: external trigger mode on 0xFC11.
    for (identity, clusters, settings) in [
        (
            "Sunricher:HK-SL-DIM-UK",
            "0000",
            vec![
                (
                    "external_switch_type",
                    json!("three_way"),
                    json!(2),
                    0x0000,
                    0x8803,
                ),
                ("minimum_pwm", json!(20), json!(102), 0x0000, 0x7809),
            ],
        ),
        (
            "SONOFF:ZBMINIR2",
            "fc11",
            vec![(
                "external_trigger_mode",
                json!("following(on)"),
                json!(130),
                0xfc11,
                0x0016,
            )],
        ),
    ] {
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
                identity,
                "--extra-clusters",
                clusters,
                "--attribute-file",
                attributes.to_str().unwrap(),
            ],
        )
        .await;
        let resource = w.get("/api/v1/resources").await["items"][0].clone();
        let id = resource["id"].as_str().unwrap().to_owned();
        let component = resource["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["key"] == "vendor")
            .unwrap_or_else(|| panic!("{identity}: {resource}"))["id"]
            .as_str()
            .unwrap()
            .to_owned();
        for (name, value, raw, cluster, attribute) in &settings {
            let done = execute(
                &w,
                "component",
                &component,
                "vendor.set",
                json!({*name: value}),
            )
            .await;
            assert_eq!(done["status"], "succeeded", "{identity} {name}: {done}");
            state(&w, &id, &component, name, value).await;
            // A device report of the raw value decodes to the same setting.
            std::fs::write(
                &attributes,
                json!([{"endpoint":1,"cluster":cluster,"attribute":attribute,"value":raw}])
                    .to_string(),
            )
            .unwrap();
            state(&w, &id, &component, name, value).await;
        }
    }
}

#[tokio::test]
async fn legrand_device_settings_on_cluster_fc01_round_trip() {
    // Legrand 067771 dimmer (upstream lists its model ID with NUL padding): device mode (data16
    // lookup) and LED settings on 0xFC01 with Legrand code 0x1021.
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
            "Legrand: Dimmer switch w/o neutral",
            "--extra-clusters",
            "fc01",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let component = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "vendor")
        .unwrap_or_else(|| panic!("{resource}"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    for (name, value, raw, attribute) in [
        ("device_mode", json!("dimmer_on"), json!(257), 0),
        ("led_in_dark", json!("ON"), json!(true), 1),
        ("led_if_on", json!("OFF"), json!(false), 2),
    ] {
        let done = execute(
            &w,
            "component",
            &component,
            "vendor.set",
            json!({name: value}),
        )
        .await;
        assert_eq!(done["status"], "succeeded", "{name}: {done}");
        state(&w, &id, &component, name, &value).await;
        std::fs::write(
            &attributes,
            json!([{"endpoint":1,"cluster":0xfc01,"attribute":attribute,"value":raw}]).to_string(),
        )
        .unwrap();
        state(&w, &id, &component, name, &value).await;
    }
}

#[tokio::test]
async fn heiman_alarm_status_settings_and_self_test() {
    // Heiman smoke alarm: status bitmaps on 0xFC90 (code 0x120B) read as named flags, a
    // writable mute, and the IAS Zone self-test.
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
            "HEIMAN:HS1SA-EF-3.0",
            "--extra-clusters",
            "fc90,0500",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let component = |key: &str| {
        resource["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["key"] == key)
            .unwrap_or_else(|| panic!("{key}: {resource}"))["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let vendor = component("vendor");
    for (raw, expected) in [
        (json!(5), json!("fault | short_circuit_fault")),
        (json!(0), json!("normal")),
    ] {
        std::fs::write(
            &attributes,
            json!([{"endpoint":1,"cluster":0xfc90,"attribute":2,"value":raw}]).to_string(),
        )
        .unwrap();
        state(&w, &id, &vendor, "fault_state", &expected).await;
    }
    let refused = w
        .submit(&request(
            "component",
            &vendor,
            "vendor.set",
            json!({"fault_state":"normal"}),
        ))
        .await;
    assert!(matches!(refused.status().as_u16(), 400 | 422));
    let done = execute(
        &w,
        "component",
        &vendor,
        "vendor.set",
        json!({"temporary_mute": true}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    state(&w, &id, &vendor, "temporary_mute", &json!(true)).await;
    let test = execute(
        &w,
        "component",
        &component("ias_zone"),
        "ias_zone.self_test",
        json!({}),
    )
    .await;
    assert_eq!(test["status"], "succeeded", "{test}");
    assert_eq!(test["result"]["payload_hex"], "0101", "{test}");
}

#[tokio::test]
async fn schneider_visa_settings_use_the_device_specific_values_and_type() {
    // E8332DST350ZB declares its 0xFC04 settings as enum8 and its own indicator mode values
    // (consistent with load = 0), unlike sibling models.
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
            "Schneider Electric:E8332DST350ZB",
            "--extra-clusters",
            "fc04",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let component = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "vendor")
        .unwrap_or_else(|| panic!("{resource}"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let done = execute(
        &w,
        "component",
        &component,
        "vendor.set",
        json!({"indicator_mode": "consistent_with_load"}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    state(
        &w,
        &id,
        &component,
        "indicator_mode",
        &json!("consistent_with_load"),
    )
    .await;
    for (raw, expected) in [(1, "always_on"), (2, "reverse_with_load")] {
        std::fs::write(
            &attributes,
            json!([{"endpoint":1,"cluster":0xfc04,"attribute":2,"value":raw}]).to_string(),
        )
        .unwrap();
        state(&w, &id, &component, "indicator_mode", &json!(expected)).await;
    }
}

#[tokio::test]
async fn sonoff_detached_relays_keep_their_other_outlets_and_inching_writes_one_channel() {
    // SONOFF MINI-ZB2GS: the detached relay outlets are bits 0 and 1 of 0xFC11/0x0019; each
    // channel's inching is one eWeLink protocol command (0xFC11 command 0x01, code 0x1286).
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
            "SONOFF:MINI-ZB2GS",
            "--extra-clusters",
            "fc11",
            "--extra-endpoints",
            "2",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let component = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "vendor")
        .unwrap_or_else(|| panic!("{resource}"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // The device reports outlet 2 detached.
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0xfc11,"attribute":0x0019,"value":2}]).to_string(),
    )
    .unwrap();
    states(
        &w,
        &id,
        &component,
        &[
            ("detach_relay_outlet1", json!("DISABLE")),
            ("detach_relay_outlet2", json!("ENABLE")),
        ],
    )
    .await;
    // Detaching outlet 1 writes both bits: outlet 2 stays as observed.
    for (written, expected) in [
        (
            json!({"detach_relay_outlet1":"ENABLE"}),
            ["ENABLE", "ENABLE"],
        ),
        (
            json!({"detach_relay_outlet2":"DISABLE"}),
            ["ENABLE", "DISABLE"],
        ),
    ] {
        let done = execute(&w, "component", &component, "vendor.set", written).await;
        assert_eq!(done["status"], "succeeded", "{done}");
        states(
            &w,
            &id,
            &component,
            &[
                ("detach_relay_outlet1", json!(expected[0])),
                ("detach_relay_outlet2", json!(expected[1])),
            ],
        )
        .await;
    }

    // Inching takes a channel's flag, time and mode together; a partial, mixed or out of range
    // write is refused rather than sent with guessed fields.
    for refused in [
        json!({"detach_relay_outlet1":"ON"}),
        json!({"inching_time_l2":1.5}),
        json!({"inching_control_l2":"ENABLE","inching_time_l2":1.5}),
        json!({"inching_control_l1":"ENABLE","inching_time_l2":1.5,"inching_mode_l2":"ON"}),
        json!({"inching_control_l2":"ENABLE","inching_time_l2":0.2,"inching_mode_l2":"ON"}),
        json!({"inching_control_l2":"ENABLE","inching_time_l2":1.5,"inching_mode_l2":"ON","network_indicator":true}),
    ] {
        let response = w
            .submit(&request(
                "component",
                &component,
                "vendor.set",
                refused.clone(),
            ))
            .await;
        assert!(
            matches!(response.status().as_u16(), 400 | 422),
            "{refused}: {}",
            response.status()
        );
    }
    // Channel 2 (endpoint 2) enabled for 1.5 s (3 half seconds), switching on after it; channel
    // 1 disabled with 3599.5 s (7199 half seconds), switching off.
    for (written, payload) in [
        (
            json!({"inching_control_l2":"ENABLE","inching_time_l2":1.5,"inching_mode_l2":"ON"}),
            "0117078081010300000012",
        ),
        (
            json!({"inching_control_l1":"DISABLE","inching_time_l1":3599.5,"inching_mode_l1":"OFF"}),
            "0117078000001f1c000092",
        ),
    ] {
        let done = execute(&w, "component", &component, "vendor.set", written).await;
        assert_eq!(done["status"], "succeeded", "{done}");
        assert_eq!(done["result"]["cluster"], 0xfc11, "{done}");
        assert_eq!(done["result"]["command"], 1, "{done}");
        assert_eq!(done["result"]["payload_hex"], payload, "{done}");
    }
}

#[tokio::test]
async fn ts110e_dimmers_take_tuya_levels_or_on_first_and_their_brightness_limits() {
    for (identity, profile) in [
        ("_TZ3210_ngqk6jia:TS110E", "vendor.tuya_ts110e_1gang_2"),
        ("_TZ3210_zxbtub8r:TS110E", "vendor.tuya_ts110e_1gang_1"),
    ] {
        let tuya = profile.ends_with("_2");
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
                identity,
                "--extra-clusters",
                "0008",
                "--attribute-file",
                attributes.to_str().unwrap(),
            ],
        )
        .await;
        let resource = w.get("/api/v1/resources").await["items"][0].clone();
        assert_eq!(resource["profile_id"], profile, "{resource}");
        let id = resource["id"].as_str().unwrap().to_owned();
        let with = |capability: &str| {
            resource["components"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| {
                    c["capabilities"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|v| v["id"] == capability)
                })
                .unwrap_or_else(|| panic!("no {capability}: {resource}"))["id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let level = with("zeesm.level");
        let vendor = resource["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["key"] == "vendor")
            .unwrap_or_else(|| panic!("{resource}"))["id"]
            .as_str()
            .unwrap()
            .to_owned();

        // TS110E_1gang_2 takes Tuya's Move To Level (level 200 is 787 of 1000, 0x0313, with
        // the transition time 100) and reports the level in 0xF000; TS110E_1gang_1 takes On
        // before the standard Move To Level With On/Off.
        let done = execute(
            &w,
            "component",
            &level,
            "level.set",
            json!({"level":200,"with_on_off":true}),
        )
        .await;
        assert_eq!(done["status"], "succeeded", "{identity}: {done}");
        let frames = if tuya {
            json!([{"cluster":8,"command_hex":"f013036400"}])
        } else {
            json!([{"cluster":6,"command_hex":"01"},{"cluster":8,"command_hex":"04c80000"}])
        };
        assert_eq!(done["result"]["frames"], frames, "{identity}: {done}");
        state(&w, &id, &level, "level", &json!(200)).await;
        // A device report of 0xF000 = 250 is level 64 on the 0-254 scale.
        std::fs::write(
            &attributes,
            json!([{"endpoint":1,"cluster":8,"attribute":0xf000,"value":250}]).to_string(),
        )
        .unwrap();
        state(&w, &id, &level, "level", &json!(64)).await;
        // Tuya's Move To Level has its own transition time: a requested one is refused.
        let done = execute(
            &w,
            "component",
            &level,
            "level.set",
            json!({"level":100,"transition_ms":500}),
        )
        .await;
        assert_eq!(
            done["status"],
            if tuya { "failed" } else { "succeeded" },
            "{identity}: {done}"
        );

        // Brightness limits 1-255 kept as 0-1000: 10 is 35, 1000 reads as 255.
        let done = execute(
            &w,
            "component",
            &vendor,
            "vendor.set",
            json!({"min_brightness":10}),
        )
        .await;
        assert_eq!(done["status"], "succeeded", "{identity}: {done}");
        assert_eq!(done["result"]["manufacturer"], Value::Null, "{done}");
        state(&w, &id, &vendor, "min_brightness", &json!(10)).await;
        std::fs::write(
            &attributes,
            json!([{"endpoint":1,"cluster":8,"attribute":0xfc04,"value":1000},
                   {"endpoint":1,"cluster":8,"attribute":0xfc03,"value":35}])
            .to_string(),
        )
        .unwrap();
        states(
            &w,
            &id,
            &vendor,
            &[
                ("max_brightness", json!(255)),
                ("min_brightness", json!(10)),
            ],
        )
        .await;
        for refused in [json!({"min_brightness":0}), json!({"max_brightness":256})] {
            let response = w
                .submit(&request(
                    "component",
                    &vendor,
                    "vendor.set",
                    refused.clone(),
                ))
                .await;
            assert!(
                matches!(response.status().as_u16(), 400 | 422),
                "{refused}: {}",
                response.status()
            );
        }
        // The light type (TS110E_1gang_2) or switch type (TS110E_1gang_1) on 0xFC02.
        let (setting, value) = if tuya {
            ("light_type", "halogen")
        } else {
            ("switch_type", "state")
        };
        let done = execute(
            &w,
            "component",
            &vendor,
            "vendor.set",
            json!({setting: value}),
        )
        .await;
        assert_eq!(done["status"], "succeeded", "{identity}: {done}");
        state(&w, &id, &vendor, setting, &json!(value)).await;
        std::fs::write(
            &attributes,
            json!([{"endpoint":1,"cluster":8,"attribute":0xfc02,"value":0}]).to_string(),
        )
        .unwrap();
        let first = if tuya { "led" } else { "momentary" };
        state(&w, &id, &vendor, setting, &json!(first)).await;
        // TS110E_1gang_2's countdown: On/Off command 0xF0 with the seconds as four bytes.
        if tuya {
            let done = execute(
                &w,
                "component",
                &vendor,
                "vendor.set",
                json!({"countdown":90}),
            )
            .await;
            assert_eq!(done["status"], "succeeded", "{done}");
            assert_eq!(
                (
                    done["result"]["cluster"].clone(),
                    done["result"]["command"].clone(),
                    done["result"]["payload_hex"].clone()
                ),
                (json!(6), json!(0xf0), json!("5a000000")),
                "{done}"
            );
        }
    }
}

/// Device files' own settings transcribed in this batch (tools/zcl/import_manufacturer_attributes.py
/// `HAND_TZ`, `HAND_FZ`): write-only settings send the raw value upstream sends and are
/// described as write-only, command settings send their command, and readable settings
/// round-trip through the emulated device.
#[tokio::test]
async fn device_file_settings_write_their_raw_values_and_round_trip() {
    // (identity, extra clusters, setting, value, expected wire: attribute value or command
    // payload, manufacturer code)
    for (identity, clusters, name, value, wire, code) in [
        // Window Covering 0xE000, seconds, Schneider code.
        (
            "zeesm emulator:PUCK/SHUTTER/1",
            "0102",
            "lift_duration",
            json!(120),
            json!(120),
            json!(0x105e),
        ),
        // IAS Zone CurrentZoneSensitivityLevel.
        (
            "zeesm emulator:TS0210",
            "0500",
            "sensitivity",
            json!(25),
            json!(25),
            Value::Null,
        ),
        // Basic 0x4005 with the Müller Licht code.
        (
            "_TZ3210_mntza0sw:TS0505B",
            "0000",
            "tint_scene",
            json!(3),
            json!(3),
            json!(0x121b),
        ),
        // Thermostat 0x4105 in seconds for 2 hours.
        (
            "zeesm emulator:STLO-23",
            "0201",
            "peak_demand_icon",
            json!(2),
            json!(7200),
            Value::Null,
        ),
        // On/Off 0x2000, 1 restores the relay.
        (
            "zeesm emulator:00090bdc",
            "0006",
            "power_outage_memory",
            json!(true),
            json!(1),
            Value::Null,
        ),
        // Basic 0x400A with the Leedarson code.
        (
            "zeesm emulator:A001082",
            "0000",
            "alert_behaviour",
            json!("siren"),
            json!(2),
            json!(0x1168),
        ),
        // On/Off Off command without payload.
        (
            "zeesm emulator:MIR-SM200",
            "0006",
            "silence",
            json!("ON"),
            json!(""),
            Value::Null,
        ),
        // Legrand 0xFC41 command 0x00 with the mode as its one-byte buffer.
        (
            "zeesm emulator: Contactor",
            "fc41",
            "auto_mode",
            json!("auto"),
            json!("02"),
            json!(0x1021),
        ),
    ] {
        let w = World::start_extra(
            false,
            0,
            1,
            0,
            false,
            &["--identity", identity, "--extra-clusters", clusters],
        )
        .await;
        let resource = w.get("/api/v1/resources").await["items"][0].clone();
        let vendor = resource["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["key"] == "vendor")
            .unwrap_or_else(|| panic!("{identity}: {resource}"))
            .clone();
        let component = vendor["id"].as_str().unwrap().to_owned();
        // No reported state: the setting is offered for writing only.
        assert_eq!(
            vendor["capabilities"][0]["properties"][name]["access"], "write",
            "{identity} {name}: {vendor}"
        );
        let done = execute(
            &w,
            "component",
            &component,
            "vendor.set",
            json!({name: value}),
        )
        .await;
        assert_eq!(done["status"], "succeeded", "{identity} {name}: {done}");
        if wire.is_string() {
            assert_eq!(
                done["result"]["payload_hex"], wire,
                "{identity} {name}: {done}"
            );
        } else {
            assert_eq!(done["result"]["value"], wire, "{identity} {name}: {done}");
        }
        if !code.is_null() {
            assert_eq!(
                done["result"]["manufacturer"], code,
                "{identity} {name}: {done}"
            );
        }
        // A value outside the setting's names is refused at admission.
        let refused = w
            .submit(&request(
                "component",
                &component,
                "vendor.set",
                json!({name: "not_a_value"}),
            ))
            .await;
        assert!(
            matches!(refused.status().as_u16(), 400 | 422),
            "{identity} {name}: {}",
            refused.status()
        );
    }
    // Readable settings and readings: keen vent pressure (0x0403 0x0020 / 1,000), the NodOn IR
    // blaster's holder offset (int16 tenths), the TI router's transmit power, the CTM group and
    // astro clock settings, the TS0004 backlight mode, Datek's hardware version, the TS020C
    // illuminance on 0xE002, Lytko thermostat and display settings per endpoint, the
    // SmartThings accelerometer, Centralite humidity, BITUO total powers, the Heiman radar
    // indicator, NodOn impulse mode and window covering switch type, Yandex settings read from
    // their attribute and set by command, the Tuya motion sensor's IAS sensitivity and keep time,
    // and the PushOk counter's Analog Output frequency and count.
    for (model, manufacturer) in [
        ("RS-THP-MP-1.0", ""),
        ("IRB-4-1-00", ""),
        ("ti.router", ""),
        ("Mikrofon", ""),
        ("mTouch Astro", ""),
        ("TS0004", "_TZ3000_ncb6mkx8"),
        ("Meter Reader", ""),
        ("TS020C", ""),
        ("L101Z-DBI", ""),
        ("3321-S", ""),
        ("3310-G", ""),
        ("SDM02-E0", ""),
        ("HS8MIS-EF1-3.0", ""),
        ("SIN-4-1-20", ""),
        ("SIN-4-RS-20", ""),
        ("TS0202", "_TZ3000_mcxw5ehu"),
        ("POK003", ""),
    ] {
        let vendor = zeesm::vendor::matching(manufacturer, model)
            .and_then(|v| v.device)
            .unwrap_or_else(|| panic!("{manufacturer}:{model} has no table entry"));
        round_trip(model, manufacturer, vendor).await;
    }
}

/// Yandex settings read from their attribute and set with the cluster command of the same name
/// (yandex.ts `binaryWithSetCommand`, `enumLookupWithSetCommand`): the dimmer's LED indicator
/// and button mode on 0xFC03 with the old Yandex code.
#[tokio::test]
async fn yandex_settings_are_set_by_command_and_read_from_their_attribute() {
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
            "Yandex:YNDX-00530",
            "--extra-clusters",
            "fc03",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let vendor = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "vendor")
        .unwrap_or_else(|| panic!("{resource}"))
        .clone();
    let component = vendor["id"].as_str().unwrap().to_owned();
    let properties = &vendor["capabilities"][0]["properties"];
    assert_eq!(properties["button_mode"]["access"], "read_write");
    assert_eq!(
        properties["button_mode"]["enum"],
        json!(["general", "alternative"])
    );
    // A write is the setting's command (button mode 0x08, LED indicator 0x05) with the value
    // as its one byte and the Yandex code.
    for (setting, value, command, payload) in [
        ("button_mode", json!("alternative"), 0x08, "01"),
        ("led_indicator", json!("OFF"), 0x05, "00"),
    ] {
        let done = execute(
            &w,
            "component",
            &component,
            "vendor.set",
            json!({setting: value}),
        )
        .await;
        assert_eq!(done["status"], "succeeded", "{setting}: {done}");
        assert_eq!(done["result"]["cluster"], 0xfc03, "{done}");
        assert_eq!(done["result"]["command"], command, "{done}");
        assert_eq!(done["result"]["payload_hex"], payload, "{done}");
        assert_eq!(done["result"]["manufacturer"], 0x140a, "{done}");
    }
    // Reports of the attributes read as the settings' names.
    std::fs::write(
        &attributes,
        json!([
            {"endpoint":1,"cluster":0xfc03,"attribute":0x0008,"value":1},
            {"endpoint":1,"cluster":0xfc03,"attribute":0x0005,"value":true},
        ])
        .to_string(),
    )
    .unwrap();
    states(
        &w,
        &id,
        &component,
        &[
            ("button_mode", json!("alternative")),
            ("led_indicator", json!("ON")),
        ],
    )
    .await;
    let refused = w
        .submit(&request(
            "component",
            &component,
            "vendor.set",
            json!({"button_mode": "turbo"}),
        ))
        .await;
    assert!(matches!(refused.status().as_u16(), 400 | 422));
}

/// A daemon whose emulated device has this identity and these extra clusters and replays the
/// attribute file in the returned directory: (world, resource, resource ID, directory).
async fn emulated(identity: &str, clusters: &str) -> (World, Value, String, tempfile::TempDir) {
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
            identity,
            "--extra-clusters",
            clusters,
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    (w, resource, id, simulation)
}
/// The ID of the resource's component with this key.
fn keyed(resource: &Value, key: &str) -> String {
    resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == key)
        .unwrap_or_else(|| panic!("no {key} component: {resource}"))["id"]
        .as_str()
        .unwrap()
        .to_owned()
}
/// Let the emulated device report `(cluster, attribute, value)` from endpoint 1, in order.
fn reports(simulation: &tempfile::TempDir, values: &[(u16, u16, Value)]) {
    let values = values
        .iter()
        .map(|(cluster, attribute, value)| {
            json!({"endpoint":1,"cluster":cluster,"attribute":attribute,"value":value})
        })
        .collect::<Vec<_>>();
    std::fs::write(
        simulation.path().join("attributes.json"),
        json!(values).to_string(),
    )
    .unwrap();
}

/// Manufacturer tables that read standard properties their own way and settings with their
/// own values (tools/zcl/vendor_families.py): Stelpro heating from the demand and eco mode,
/// Acova system modes written by the standard action, Sinopé floor limits and loads with their
/// off values, BITUO phase energy scaled by the meter's factors and a Develco siren's reversed
/// warning byte.
#[tokio::test]
async fn vendor_families_read_standard_properties_and_take_their_own_values() {
    // Stelpro: heating from 10 % demand; eco mode (0x401C 5) is the system mode auto.
    let (w, resource, id, simulation) = emulated("Stelpro:MaestroStat", "0201").await;
    let thermostat = keyed(&resource, "thermostat");
    reports(
        &simulation,
        &[(0x0201, 0x0008, json!(40)), (0x0201, 0x401c, json!(5))],
    );
    states(
        &w,
        &id,
        &thermostat,
        &[("heating", json!(true)), ("system_mode", json!("auto"))],
    )
    .await;
    reports(&simulation, &[(0x0201, 0x0008, json!(9))]);
    state(&w, &id, &thermostat, "heating", &json!(false)).await;
    let vendor = keyed(&resource, "vendor");
    let done = execute(
        &w,
        "component",
        &vendor,
        "vendor.set",
        json!({"outdoor_temperature_display": 21.5}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    drop(w);

    // Acova: the device's own system mode values, read and written by the standard action;
    // ALCANTARA2's local temperature is no reading.
    let (w, resource, id, simulation) =
        emulated("zeesm emulator:ALCANTARA2 D1.00P1.01Z1.00", "0201").await;
    let thermostat = keyed(&resource, "thermostat");
    reports(
        &simulation,
        &[(0x0201, 0x0000, json!(2150)), (0x0201, 0x001c, json!(4))],
    );
    state(
        &w,
        &id,
        &thermostat,
        "system_mode",
        &json!("away_or_vacation"),
    )
    .await;
    state(&w, &id, &thermostat, "local_temperature", &Value::Null).await;
    // The standard value of auto is 1, Acova's 3: the device answers with 3, read as auto.
    let done = execute(
        &w,
        "component",
        &thermostat,
        "thermostat.mode.set",
        json!({"system_mode": "auto"}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    state(&w, &id, &thermostat, "system_mode", &json!("auto")).await;
    state(&w, &id, &thermostat, "local_temperature", &Value::Null).await;
    drop(w);

    // Sinopé: floor limits off at -32768, an auxiliary load disabled at 65535, the clock set
    // to the gateway's time; the thermostat heats from 10 % demand.
    let (w, resource, id, simulation) = emulated("zeesm emulator:TH1400ZB", "0201,ff01").await;
    let thermostat = keyed(&resource, "thermostat");
    let vendor = keyed(&resource, "vendor");
    reports(
        &simulation,
        &[
            (0xff01, 0x010a, json!(-32768)),
            (0xff01, 0x0118, json!(1000)),
            (0x0201, 0x0008, json!(100)),
        ],
    );
    states(
        &w,
        &id,
        &vendor,
        &[
            ("floor_max_heat_setpoint", json!("off")),
            ("aux_connected_load", json!(1000)),
        ],
    )
    .await;
    state(&w, &id, &thermostat, "heating", &json!(true)).await;
    // One setting per write.
    for setting in [
        json!({"floor_max_heat_setpoint": 28.5}),
        json!({"aux_connected_load": "disabled"}),
    ] {
        let done = execute(&w, "component", &vendor, "vendor.set", setting).await;
        assert_eq!(done["status"], "succeeded", "{done}");
    }
    states(
        &w,
        &id,
        &vendor,
        &[
            ("floor_max_heat_setpoint", json!(28.5)),
            ("aux_connected_load", json!("disabled")),
        ],
    )
    .await;
    let done = execute(
        &w,
        "component",
        &vendor,
        "vendor.set",
        json!({"thermostat_time": "now"}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    drop(w);

    // BITUO: phase energy in metering tiers, scaled by the meter's multiplier and divisor once
    // they are known.
    let (w, resource, id, simulation) = emulated("zeesm emulator:SPM02X001", "0702,0b04").await;
    let vendor = keyed(&resource, "vendor");
    reports(
        &simulation,
        &[
            (0x0702, 0x0301, json!(1)),
            (0x0702, 0x0302, json!(100)),
            (0x0702, 0x0100, json!(12345)),
            (0x0702, 0x0105, json!(250)),
        ],
    );
    states(
        &w,
        &id,
        &vendor,
        &[
            ("energy_phase_a", json!(123.45)),
            ("produced_energy_phase_c", json!(2.5)),
        ],
    )
    .await;
    drop(w);

    // Develco sirens take Start Warning's info byte reversed: emergency, strobe, medium.
    let (w, resource, _, _simulation) = emulated("frient A/S:SIRZB-110", "0502").await;
    let siren = keyed(&resource, "warning_device");
    let done = execute(&w, "component", &siren, "warning.start", json!({})).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(done["result"]["payload_hex"], "530a003200", "{done}");
}
