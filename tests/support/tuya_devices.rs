use super::*;
use zeesm::tuya::{Conv, Datapoint, DatapointExt, Device, Wire};

/// A property value whose write round-trips exactly through the datapoint conversion.
fn write_value(d: &Datapoint) -> Value {
    match (&d.conv, d.write) {
        (Conv::Lookup(values) | Conv::LookupOr(values, ..), _) => {
            json!(values[values.len() - 1].0)
        }
        (Conv::Raw, Some(Wire::Bool)) | (Conv::Invert, _) => json!(true),
        (Conv::Range([_, b, ..]), _) => json!(*b),
        (Conv::Inverted, _) => json!(30),
        // Upstream divideByFromOnly writes unscaled and reads divided: only 0 reads back.
        (Conv::ScaleFrom(_), _) => json!(0),
        (Conv::Schedule { transitions, .. }, _) => json!(
            (0..*transitions)
                .map(|i| format!("{:02}:00/{}.5", 6 + 2 * i, 17 + i))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        (Conv::SchedulePairs, _) => json!("06:30/21.5 18:00/17.0"),
        // A number inside its limits: the lower one where writes are limited, else what the
        // device value 36 reads as.
        (Conv::Number(n), _) => {
            let n = &n[0];
            if n.limit != zeesm::tuya::NUMBER_ANY && n.min.is_finite() {
                json!(n.min)
            } else {
                d.decode(&json!(36)).unwrap()
            }
        }
        (Conv::Action(values, _), _) => json!(values[0].0),
        (Conv::Texts(entries), _) => json!(entries[0].0),
        (Conv::Field { names, .. }, _) if !names.is_empty() => json!(names[names.len() - 1].0),
        (Conv::Triples(count), _) => json!(
            (0..*count)
                .map(|i| format!("{:02}:15/{}.5", 6 + i, 17 + i))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        (Conv::Chars { .. }, _) => json!("Hi"),
        (Conv::Limit, _) => json!(1200),
        _ => json!(3),
    }
}
/// What a written property reads as once the emulated device reports the written datapoint
/// back: an action reads its reported text, a clamped number its clamped value.
fn echoed(d: &Datapoint, value: &Value) -> Value {
    let (kind, data) = d.wire(value).unwrap();
    let mut frame = vec![0, 1, d.dp, kind];
    frame.extend((data.len() as u16).to_be_bytes());
    frame.extend(data);
    let parsed = zeesm::tuya::parse(&frame).unwrap();
    d.decode(&parsed[0].1).unwrap()
}
/// A device datapoint value the emulator reports for `d`; `pass` varies it so that a later
/// datapoint of a shared property reports a different value than the earlier one.
fn reported(d: &Datapoint, pass: usize) -> Value {
    match (&d.conv, d.write) {
        (Conv::Lookup(values) | Conv::LookupOr(values, ..), Some(Wire::Bool)) => {
            json!(values[pass % values.len()].1 != 0)
        }
        (Conv::Lookup(values) | Conv::LookupOr(values, ..), _) => {
            json!(values[pass % values.len()].1)
        }
        (Conv::Invert, _) | (Conv::Raw, Some(Wire::Bool)) | (Conv::Power(_), _) => {
            json!(pass % 2 == 1)
        }
        (Conv::Mode { modes, .. }, _) => json!(modes[pass % modes.len()].1),
        // A named byte of a raw datapoint.
        (
            Conv::Field {
                offset: 0,
                width: 1,
                names,
                ..
            },
            _,
        ) if !names.is_empty() => json!(format!("{:02x}", names[pass % names.len()].1)),
        // Twelve transitions: 06:00 at 21.5, then each hour later.
        (Conv::Triples(count), _) => json!(
            (0..*count)
                .map(|i| format!("{:02x}00{:02x}", 6 + i, 43))
                .collect::<String>()
        ),
        (Conv::Equals(n), _) => json!(n),
        // Raw datapoints arrive as hex: a schedule day (06:00/21.5 per transition),
        // packed electrical readings and UTF-16BE text.
        (
            Conv::Schedule {
                day, transitions, ..
            },
            _,
        ) => json!(format!(
            "{day:02x}{}",
            "060000d7".repeat(*transitions as usize)
        )),
        // 06:30 at 21.0 and 18:00 at 17.0; periods ending 06:00 (20), 18:00 (21.5), 24:00 (18).
        (Conv::SchedulePairs, _) => json!("07043f2ab422"),
        (Conv::ScheduleSegments, _) => json!("2400c86c00d79000b4"),
        // One record per known id: ON on odd passes, a value its transform reads.
        (Conv::Thresholds { records, .. }, _) => json!(
            records
                .iter()
                .map(|(id, _, _, transform)| {
                    let value: u16 = match *transform {
                        zeesm::tuya::THRESHOLD_FORMAT => 82,
                        zeesm::tuya::THRESHOLD_BAUD => 3,
                        _ => 10 + pass as u16,
                    };
                    format!("{id:02x}{:02x}{value:04x}", pass % 2)
                })
                .collect::<String>()
        ),
        (Conv::Phase { .. }, _) => json!("0926000092999986000000"),
        (Conv::Utf16, _) => json!("005a0069"),
        _ => json!(215 + pass),
    }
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

/// A daemon and emulator for one fingerprinted Tuya device: the world, its resource and
/// Tuya component, and the directory of the attribute file the emulator reports from.
async fn tuya_world(
    device: &Device,
    manufacturer: &str,
) -> (World, String, String, tempfile::TempDir) {
    tuya_world_as(device, manufacturer, "TS0601").await
}
/// [`tuya_world`] for a device of any model ID: a TS0601 through the emulator's Tuya
/// device, another model through its identity with the Tuya cluster on endpoint 1.
async fn tuya_world_as(
    device: &Device,
    manufacturer: &str,
    model: &str,
) -> (World, String, String, tempfile::TempDir) {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    std::fs::write(&attributes, "[]").unwrap();
    let identity = format!("{manufacturer}:{model}");
    let file = attributes.to_str().unwrap();
    let arguments = if model == "TS0601" {
        vec!["--tuya", manufacturer, "--attribute-file", file]
    } else {
        vec![
            "--identity",
            &identity,
            "--extra-clusters",
            "ef00",
            "--attribute-file",
            file,
        ]
    };
    let w = World::start_extra(false, 0, 1, 0, false, &arguments).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    assert_eq!(
        resource["profile_id"],
        format!("tuya.{}", device.key),
        "{resource}"
    );
    let id = resource["id"].as_str().unwrap().to_owned();
    let component = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "tuya")
        .unwrap_or_else(|| panic!("{resource}"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    (w, id, component, simulation)
}
/// Let the emulated device report `(datapoint, value)` pairs, in order.
fn report(simulation: &tempfile::TempDir, values: &[(u8, Value)]) {
    let values = values
        .iter()
        .map(|(dp, value)| json!({"endpoint":1,"cluster":zeesm::tuya::CLUSTER,"attribute":dp,"value":value}))
        .collect::<Vec<_>>();
    std::fs::write(
        simulation.path().join("attributes.json"),
        json!(values).to_string(),
    )
    .unwrap();
}

#[tokio::test]
async fn sampled_imported_tuya_devices_decode_reports_and_write_datapoints() {
    // Candidates: TS0601 devices with at least three mapped datapoints, one writable.
    let devices = zeesm::tuya::devices();
    // Name pairs that select their own imported definition without further identity.
    let prints = zeesm::tuya::fingerprints()
        .iter()
        .filter(|f| {
            zeesm::tuya::device(f.manufacturer.get(), f.model.get()).is_some_and(|d| {
                devices
                    .get(usize::from(f.device))
                    .is_some_and(|x| std::ptr::eq(d, x))
            })
        })
        .map(|f| (f.manufacturer.get(), f.model.get(), f.device))
        .collect::<Vec<_>>();
    let candidates = prints
        .iter()
        .filter(|(_, model, _)| *model == "TS0601")
        .filter(|(_, _, i)| {
            let d = &devices[*i as usize];
            d.datapoints.len() >= 3 && d.datapoints.iter().any(|p| p.write.is_some())
        })
        .collect::<Vec<_>>();
    assert!(candidates.len() > 100, "{}", candidates.len());
    // Deterministic pseudo-random sample, reproducible from the seed.
    let mut seed = 0x5eed_u64;
    let mut sample = vec![];
    while sample.len() < 4 {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let pick = candidates[(seed >> 33) as usize % candidates.len()];
        if !sample
            .iter()
            .any(|(_, _, i): &&(&str, &str, u16)| *i == pick.2)
        {
            sample.push(pick);
        }
    }
    // Always cover the structured families: a schedule day, packed electrical readings and
    // a writable property that several datapoints report.
    for family in [
        (|_: &Device, d: &Datapoint| matches!(d.conv, Conv::Schedule { .. }) && d.write.is_some())
            as fn(&Device, &Datapoint) -> bool,
        |_, d| matches!(d.conv, Conv::Phase { .. }),
        |device, d| device.sources(d.name.get()).count() > 1 && d.write.is_some(),
        |_, d| matches!(d.conv, Conv::Thresholds { layout, .. } if layout == zeesm::tuya::THRESHOLDS_ALL),
        |_, d| matches!(d.conv, Conv::SchedulePairs),
    ] {
        if let Some(pick) = candidates.iter().find(|(_, _, i)| {
            let device = &devices[*i as usize];
            device.datapoints.iter().any(|d| family(device, d))
        }) && !sample.iter().any(|(_, _, i)| *i == pick.2)
        {
            sample.push(*pick);
        }
    }
    for (manufacturer, _, index) in sample {
        let device = &devices[*index as usize];
        round_trip(device, manufacturer, "TS0601").await;
    }
}

/// One emulated device of a Tuya table entry: a report of every mapped datapoint decoded,
/// every writable datapoint written and read back, a read-only property and an unknown name
/// refused. Returns the world for further checks.
async fn round_trip(
    device: &Device,
    manufacturer: &str,
    model: &str,
) -> (World, String, String, tempfile::TempDir) {
    eprintln!(
        "Tuya device {} {} ({manufacturer}:{model})",
        device.vendor, device.model
    );
    let (w, id, component, simulation) = tuya_world_as(device, manufacturer, model).await;
    let query = execute(&w, "component", &component, "tuya.query", json!({})).await;
    assert_eq!(query["status"], "succeeded", "{query}");

    // Device reports for every mapped datapoint. A property that several datapoints
    // report takes one of them per pass, so each pass expects one value per property.
    for pass in 0.. {
        let batch = device
            .datapoints
            .iter()
            .filter(|d| {
                device
                    .sources(d.name.get())
                    .nth(pass)
                    .is_some_and(|s| s.dp == d.dp)
            })
            .collect::<Vec<_>>();
        if batch.is_empty() {
            break;
        }
        report(
            &simulation,
            &batch
                .iter()
                .map(|d| (d.dp, reported(d, pass)))
                .collect::<Vec<_>>(),
        );
        let expected = batch
            .iter()
            .flat_map(|d| d.decode_all(&reported(d, pass)))
            .collect::<Vec<_>>();
        states(&w, &id, &component, &expected).await;
    }

    // Every writable datapoint round-trips; one write request carries up to eight
    // datapoints, staying within the API request budget.
    let writable = device
        .datapoints
        .iter()
        .filter(|d| d.write.is_some())
        .collect::<Vec<_>>();
    for chunk in writable.chunks(8) {
        // A threshold datapoint is written through its first record's state, keeping the
        // record's reported value.
        let values = chunk
            .iter()
            .map(|d| match d.conv {
                Conv::Thresholds { records, .. } => (records[0].1.get().to_owned(), json!("ON")),
                _ => (d.name.get().to_owned(), write_value(d)),
            })
            .collect::<serde_json::Map<_, _>>();
        let done = execute(
            &w,
            "component",
            &component,
            "tuya.set",
            Value::Object(values.clone()),
        )
        .await;
        assert_eq!(done["status"], "succeeded", "{values:?}: {done}");
        let expected = values
            .iter()
            .map(|(k, v)| match device.named(k) {
                Some(d) if !matches!(d.conv, Conv::Thresholds { .. }) => {
                    (d.name.get(), echoed(d, v))
                }
                _ => (k.as_str(), v.clone()),
            })
            .collect::<Vec<_>>();
        states(&w, &id, &component, &expected).await;
    }
    // Read-only properties and unknown names are refused at admission.
    if let Some(d) = device.datapoints.iter().find(|d| {
        device
            .named(d.name.get())
            .is_some_and(|p| p.write.is_none())
    }) {
        let refused = w
            .submit(&request(
                "component",
                &component,
                "tuya.set",
                json!({d.name: 1}),
            ))
            .await;
        let status = refused.status().as_u16();
        assert!(
            matches!(status, 400 | 422),
            "{}: {status} {}",
            d.name,
            refused.text().await.unwrap()
        );
    }
    let refused = w
        .submit(&request(
            "component",
            &component,
            "tuya.set",
            json!({"not_a_datapoint": 1}),
        ))
        .await;
    assert!(matches!(refused.status().as_u16(), 400 | 422));
    (w, id, component, simulation)
}

#[tokio::test]
async fn tuya_properties_follow_every_reporting_datapoint_and_lookup_fallbacks() {
    let device = |model: &str| {
        let devices = zeesm::tuya::devices();
        let f = zeesm::tuya::fingerprints()
            .iter()
            .find(|f| {
                f.model == "TS0601"
                    && devices
                        .get(usize::from(f.device))
                        .is_some_and(|d| d.model == model)
            })
            .unwrap();
        (&devices[usize::from(f.device)], f.manufacturer.get())
    };

    // A curtain motor reports its target (dp 2) and current position (dp 3); a write goes
    // to the target, and the device answers with that datapoint.
    let (curtain, manufacturer) = device("BL82-TYZ1");
    let (w, id, component, simulation) = tuya_world(curtain, manufacturer).await;
    for (dp, value) in [(3, 40), (2, 55), (3, 62)] {
        report(&simulation, &[(dp, json!(value))]);
        states(&w, &id, &component, &[("position", json!(value))]).await;
    }
    let done = execute(
        &w,
        "component",
        &component,
        "tuya.set",
        json!({"position": 70}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    states(&w, &id, &component, &[("position", json!(70))]).await;
    drop(w);

    // Each of six scene buttons reports the shared action on its own datapoint.
    let (switch, manufacturer) = device("TO-6 W/B");
    let (w, id, component, simulation) = tuya_world(switch, manufacturer).await;
    for button in [4u8, 6, 1] {
        report(&simulation, &[(button, json!(0))]);
        states(
            &w,
            &id,
            &component,
            &[("action", json!(format!("scene_{button}")))],
        )
        .await;
    }
    let refused = w
        .submit(&request(
            "component",
            &component,
            "tuya.set",
            json!({"action": "scene_2"}),
        ))
        .await;
    assert!(matches!(refused.status().as_u16(), 400 | 422));
    drop(w);

    // A running state outside the listed values reads as the lookup's fallback.
    let (thermostat, manufacturer) = device("EONE");
    let (w, id, component, simulation) = tuya_world(thermostat, manufacturer).await;
    for (raw, state) in [(1, "heat"), (0, "idle"), (3, "cool")] {
        report(&simulation, &[(3, json!(raw))]);
        states(&w, &id, &component, &[("running_state", json!(state))]).await;
    }
}

/// The imported definition and a fingerprint manufacturer of a TS0601 model.
fn ts0601(model: &str) -> (&'static Device, &'static str) {
    let devices = zeesm::tuya::devices();
    let f = zeesm::tuya::fingerprints()
        .iter()
        .find(|f| {
            f.model == "TS0601"
                && devices
                    .get(usize::from(f.device))
                    .is_some_and(|d| d.model == model)
        })
        .unwrap_or_else(|| panic!("{model}"));
    (&devices[usize::from(f.device)], f.manufacturer.get())
}
async fn refused(w: &World, component: &str, arguments: Value) {
    let response = w
        .submit(&request(
            "component",
            component,
            "tuya.set",
            arguments.clone(),
        ))
        .await;
    assert!(
        matches!(response.status().as_u16(), 400 | 422),
        "{arguments}: {}",
        response.status()
    );
}

#[tokio::test]
async fn transcribed_converters_read_and_write_through_the_gateway() {
    // A thermostat reading preset and system mode from one datapoint, writing each alone.
    let (trv, manufacturer) = ts0601("TRV601");
    let (w, id, component, simulation) = tuya_world(trv, manufacturer).await;
    report(&simulation, &[(1, json!(1))]);
    states(
        &w,
        &id,
        &component,
        &[("preset", json!("manual")), ("system_mode", json!("auto"))],
    )
    .await;
    let done = execute(
        &w,
        "component",
        &component,
        "tuya.set",
        json!({"system_mode": "heat"}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    // The device reports datapoint 1 = 3 back, which reads preset on and system mode heat.
    states(
        &w,
        &id,
        &component,
        &[("preset", json!("on")), ("system_mode", json!("heat"))],
    )
    .await;
    refused(&w, &component, json!({"datapoint_1": 1})).await;
    drop(w);

    // A water meter: consumption from the last four bytes of a raw report, a fault bitmap as
    // text, and a frame too short to read.
    let (meter, manufacturer) = ts0601("TS0601_water_meter");
    let (w, id, component, simulation) = tuya_world(meter, manufacturer).await;
    report(
        &simulation,
        &[
            (2, json!("000000000000303a")),
            (5, json!(3)),
            (18, json!("000004d2")),
        ],
    );
    states(
        &w,
        &id,
        &component,
        &[
            ("month_consumption", json!(12.346)),
            ("faults", json!("battery_alarm,magnetism_alarm")),
            ("reverse_water_consumed", json!(1.234)),
        ],
    )
    .await;
    report(&simulation, &[(2, json!("0000303b")), (5, json!(0))]);
    states(&w, &id, &component, &[("faults", json!("no_alarm"))]).await;
    states(&w, &id, &component, &[("month_consumption", json!(12.346))]).await;
    drop(w);

    // A fan: speed (v + 1) * 51 written as an enum clamped to 0-4, a countdown in hours.
    let (fan, manufacturer) = ts0601("_TZE284_z5jz7wpo");
    let (w, id, component, simulation) = tuya_world(fan, manufacturer).await;
    report(&simulation, &[(3, json!(1)), (2, json!(5400))]);
    states(
        &w,
        &id,
        &component,
        &[("speed", json!(102)), ("countdown_hours", json!(1.5))],
    )
    .await;
    let done = execute(
        &w,
        "component",
        &component,
        "tuya.set",
        json!({"speed": 600, "countdown_hours": 20}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    states(
        &w,
        &id,
        &component,
        &[("speed", json!(255)), ("countdown_hours", json!(12))],
    )
    .await;
    drop(w);

    // Switch names kept as UTF-8 bytes written as hexadecimal digits.
    let (scenes, manufacturer) = ts0601("M8Pro");
    let (w, id, component, simulation) = tuya_world(scenes, manufacturer).await;
    report(
        &simulation,
        &[(103, json!("004b0069007400630068006500c200a9"))],
    );
    states(&w, &id, &component, &[("name_l1", json!("Kitche\u{a9}"))]).await;
    let done = execute(
        &w,
        "component",
        &component,
        "tuya.set",
        json!({"name_l2": "Hall"}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    states(&w, &id, &component, &[("name_l2", json!("Hall"))]).await;
    refused(&w, &component, json!({"name_l2": "x".repeat(17)})).await;
    drop(w);

    // A refresh command whose reports read idle, and a cover limit that cannot be unset.
    let (valve, manufacturer) = ts0601("NAS-WV03B");
    let (w, id, component, _simulation) = tuya_world(valve, manufacturer).await;
    let done = execute(
        &w,
        "component",
        &component,
        "tuya.set",
        json!({"refresh": "refresh"}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    states(&w, &id, &component, &[("refresh", json!("idle"))]).await;
    refused(&w, &component, json!({"refresh": "idle"})).await;
    drop(w);
    let (cover, manufacturer) = ts0601("TS0601_cover_4");
    let (w, _, component, _simulation) = tuya_world(cover, manufacturer).await;
    refused(&w, &component, json!({"set_upper_limit": 0})).await;
    let done = execute(
        &w,
        "component",
        &component,
        "tuya.set",
        json!({"set_upper_limit": 1200}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    drop(w);

    // A write-only report interval inside fixed bytes.
    let (monitor, manufacturer) = ts0601("SPM01V2");
    let (w, _, component, _simulation) = tuya_world(monitor, manufacturer).await;
    let done = execute(
        &w,
        "component",
        &component,
        "tuya.set",
        json!({"data_report_duration": 60}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
}

/// Time synchronizations the emulated device received unasked, as its answer to a query
/// operation reports them.
async fn time_pushes(w: &World, component: &str) -> u64 {
    let done = execute(w, "component", component, "tuya.query", json!({})).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    done["result"]["time_pushes"]
        .as_u64()
        .unwrap_or_else(|| panic!("{done}"))
}

#[tokio::test]
async fn tuya_base_options_push_the_time_query_and_bind_basic() {
    // TRV601 asks for regular time updates and answers time requests from 1970: its first
    // report brings one unasked time synchronization, the next within the hour none.
    let (trv, manufacturer) = ts0601("TRV601");
    let (w, id, component, simulation) = tuya_world(trv, manufacturer).await;
    report(&simulation, &[(6, json!(1))]);
    states(&w, &id, &component, &[("running_state", json!("heat"))]).await;
    let mut pushed = 0;
    for _ in 0..40 {
        pushed = time_pushes(&w, &component).await;
        if pushed > 0 {
            break;
        }
        tokio::time::sleep(Wait::from_millis(250)).await;
    }
    assert_eq!(pushed, 1);
    report(&simulation, &[(6, json!(0))]);
    states(&w, &id, &component, &[("running_state", json!("idle"))]).await;
    assert_eq!(time_pushes(&w, &component).await, 1);
    drop(w);

    // A smoke detector without a time epoch is sent no time, and setup binds its Basic
    // cluster to the gateway.
    let (smoke, manufacturer) = ts0601("TS0601_smoke_co");
    let (mut w, id, component, simulation) = tuya_world(smoke, manufacturer).await;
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
    report(&simulation, &[(15, json!(80))]);
    states(&w, &id, &component, &[("battery", json!(80))]).await;
    assert_eq!(time_pushes(&w, &component).await, 0);
    let mut bound = Value::Null;
    for _ in 0..120 {
        bound = w.get("/api/v1/bindings").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["cluster"] == 0)
            .cloned()
            .unwrap_or(Value::Null);
        if bound["status"] == "confirmed" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(250)).await;
    }
    let operations = w.get("/api/v1/operations?limit=250").await;
    assert_eq!(bound["status"], "confirmed", "{bound} {operations}");
    assert_eq!(bound["origin"], "device_setup", "{bound}");
    assert_eq!(bound["source"], component, "{bound}");
    drop(w);

    // TOWSMR1 queries its datapoints every 10 s: a value the device holds without reporting
    // it is observed through the next query (device setup, which queries too, is off in this
    // world). The first query follows the maintenance tick that schedules it (30 s) by one
    // interval.
    let (breaker, manufacturer) = ts0601("TOWSMR1");
    let (w, id, component, simulation) = tuya_world(breaker, manufacturer).await;
    std::fs::write(
        simulation.path().join("attributes.json"),
        json!([{"endpoint":1,"cluster":zeesm::tuya::CLUSTER,"attribute":131,"value":215,"silent":true}]).to_string(),
    )
    .unwrap();
    let mut observed = Value::Null;
    for _ in 0..300 {
        let s = w
            .get(&format!("/api/v1/resources/{id}/state?limit=200"))
            .await;
        observed = s["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["path"] == format!("{component}/temperature").as_str())
            .map(|i| i["observation"]["value"].clone())
            .unwrap_or(Value::Null);
        if !observed.is_null() {
            break;
        }
        tokio::time::sleep(Wait::from_millis(250)).await;
    }
    assert_eq!(observed.as_f64(), Some(21.5), "{observed}");
}

#[tokio::test]
async fn breaker_thresholds_and_faults_read_and_write_one_alarm() {
    let devices = zeesm::tuya::devices();
    let f = zeesm::tuya::fingerprints()
        .iter()
        .find(|f| {
            f.model == "TS0601"
                && devices
                    .get(usize::from(f.device))
                    .is_some_and(|d| d.model == "STB3L-125-ZJ")
        })
        .unwrap();
    let breaker = &devices[usize::from(f.device)];
    let (w, id, component, simulation) = tuya_world(breaker, f.manufacturer.get()).await;
    // Over current ON at 63 A, over voltage OFF at 250 V; short circuit and surge faults.
    report(
        &simulation,
        &[(18, json!("0101003f030000fa")), (9, json!(3))],
    );
    states(
        &w,
        &id,
        &component,
        &[
            ("over_current_breaker", json!("ON")),
            ("over_current_threshold", json!(63)),
            ("over_voltage_breaker", json!("OFF")),
            ("over_voltage_threshold", json!(250)),
            ("faults", json!(["short_circuit", "surge"])),
        ],
    )
    .await;
    // A new threshold keeps the observed breaker state; the device's answer reads back.
    let done = execute(
        &w,
        "component",
        &component,
        "tuya.set",
        json!({"over_voltage_threshold": 265}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    states(
        &w,
        &id,
        &component,
        &[
            ("over_voltage_breaker", json!("OFF")),
            ("over_voltage_threshold", json!(265)),
        ],
    )
    .await;
    let done = execute(
        &w,
        "component",
        &component,
        "tuya.set",
        json!({"over_current_breaker": "OFF"}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    states(
        &w,
        &id,
        &component,
        &[
            ("over_current_breaker", json!("OFF")),
            ("over_current_threshold", json!(63)),
        ],
    )
    .await;
    // A pair never reported, two alarms at once, a first-record value beyond one byte and the
    // read-only fault list are refused.
    for arguments in [
        json!({"under_voltage_breaker": "ON"}),
        json!({"over_current_threshold": 10, "over_voltage_threshold": 250}),
        json!({"over_current_threshold": 300}),
        json!({"faults": ["surge"]}),
    ] {
        let refused = w
            .submit(&request(
                "component",
                &component,
                "tuya.set",
                arguments.clone(),
            ))
            .await;
        assert!(
            matches!(refused.status().as_u16(), 400 | 422),
            "{arguments}"
        );
    }
}

/// The properties the readers of a datapoint decode from the value a write sends to it, as
/// the emulated device reports the written datapoint back.
fn written_back(device: &Device, alias: &Datapoint, value: &Value) -> Vec<(&'static str, Value)> {
    let (kind, data) = alias.wire(value).unwrap();
    let mut frame = vec![0, 1, alias.dp, kind];
    frame.extend((data.len() as u16).to_be_bytes());
    frame.extend(data);
    let parsed = zeesm::tuya::parse(&frame).unwrap();
    device
        .datapoint(alias.dp)
        .map(|r| r.decode_all(&parsed[0].1))
        .unwrap_or_default()
}

/// Round-trips one table entry through the gateway (`round_trip`), then decodes two device
/// values of every datapoint read as several properties and writes every write alias, whose
/// value the datapoint's readers decode as the device reports it back.
async fn entry_reads_and_writes(
    manufacturer: &str,
    model: &str,
    upstream: &str,
) -> (World, String, tempfile::TempDir) {
    let device = zeesm::tuya::device(manufacturer, model)
        .unwrap_or_else(|| panic!("{manufacturer}:{model} has no Tuya table entry"));
    assert_eq!(device.model, upstream, "{manufacturer}:{model}");
    let (w, id, component, simulation) = round_trip(device, manufacturer, model).await;
    for d in device
        .datapoints
        .iter()
        .filter(|d| matches!(d.conv, Conv::Many(_)))
    {
        for raw in [json!(0), json!(3)] {
            report(&simulation, &[(d.dp, raw.clone())]);
            let expected = d.decode_all(&raw);
            assert!(!expected.is_empty(), "{upstream} datapoint {}", d.dp);
            states(&w, &id, &component, &expected).await;
        }
    }
    for alias in device.write_aliases.iter() {
        let value = write_value(alias);
        let done = execute(
            &w,
            "component",
            &component,
            "tuya.set",
            json!({alias.name: value}),
        )
        .await;
        assert_eq!(
            done["status"], "succeeded",
            "{} {}: {done}",
            upstream, alias.name
        );
        let expected = written_back(device, alias, &value);
        if !expected.is_empty() {
            states(&w, &id, &component, &expected).await;
        }
    }
    (w, component, simulation)
}

/// Tuya modern datapoint extends (tools/tuya/modern.py): definitions built from `dpBinary`,
/// `dpNumeric`, `dpEnumLookup`, `dpLight` and the scene actions of `combineActions` decode a
/// report of every datapoint, write every writable one and the write aliases of a datapoint
/// two extends share.
#[tokio::test]
async fn modern_datapoint_extends_read_and_write_through_the_gateway() {
    for (manufacturer, model, upstream) in [
        // Switches and two lookups sharing datapoint 102 (record and clear RF).
        ("_TZE200_o7vduidq", "TS0601", "ERC2202-Z"),
        // Two dimmers named by endpoint, with level ranges, power-on and backlight lookups.
        ("_TZE200_fjjbhx9d", "TS0601", "TS0601_dimmer_2"),
        // A Boolean trigger, an inverted read-only contact and numbers in seconds.
        ("_TZE200_nklqjk62", "TS0601", "TS0601_garage_door_opener"),
        // Eighteen scene datapoints read as one action property.
        ("_TZE200_dhke3p9w", "TS0601", "F00YK04-18-1"),
    ] {
        entry_reads_and_writes(manufacturer, model, upstream).await;
    }
}

/// Values of modern datapoint extends as upstream converts them: `dpBinary` reads its on value
/// as on and any other as off, `dpEnumLookup` reads only the values it lists, so of two
/// lookups sharing a datapoint one decodes each value, and `dpLight` levels map 0-254 onto
/// the device's 0-1,000.
#[test]
fn modern_datapoint_extends_convert_as_upstream() {
    let box_ = zeesm::tuya::device("_TZE200_o7vduidq", "TS0601").unwrap();
    let state = box_.datapoint(19).unwrap();
    assert_eq!(state.decode(&json!(true)), Some(json!("ON")));
    assert_eq!(state.decode(&json!(false)), Some(json!("OFF")));
    assert_eq!(state.wire(&json!("ON")).unwrap().1, vec![1]);
    let shared = box_.datapoint(102).unwrap();
    assert_eq!(
        shared.decode_all(&json!(1)),
        vec![("record_rf", json!("record_l2"))]
    );
    assert_eq!(
        shared.decode_all(&json!(2)),
        vec![("clear_rf", json!("clear_l1"))]
    );
    assert!(shared.decode_all(&json!(7)).is_empty());
    let clear = box_
        .write_aliases
        .iter()
        .find(|a| a.name == "clear_rf")
        .unwrap();
    assert_eq!(clear.wire(&json!("clear_l2")).unwrap().1, vec![3]);
    assert!(clear.wire(&json!("record_l1")).is_err());

    let garage = zeesm::tuya::device("_TZE200_nklqjk62", "TS0601").unwrap();
    let contact = garage.datapoint(3).unwrap();
    assert_eq!(contact.decode(&json!(true)), Some(json!(false)));
    assert!(contact.write.is_none());
    assert_eq!(
        garage.datapoint(1).unwrap().wire(&json!(true)).unwrap().1,
        vec![1]
    );

    let dimmer = zeesm::tuya::device("_TZE200_fjjbhx9d", "TS0601").unwrap();
    let level = dimmer.named("brightness_l2").unwrap();
    assert_eq!(level.dp, 8);
    assert_eq!(level.encode(&json!(254)).unwrap(), 1000);
    assert_eq!(level.decode(&json!(500)), Some(json!(127)));

    let remote = zeesm::tuya::device("_TZE200_dhke3p9w", "TS0601").unwrap();
    assert_eq!(
        remote.datapoint(101).unwrap().decode(&json!(0)),
        Some(json!("scene_17"))
    );
    assert_eq!(
        remote.datapoint(1).unwrap().decode(&json!(0)),
        Some(json!("scene_1"))
    );
}

/// Legacy Tuya converters (tools/tuya/legacy.py): one definition per transcribed family
/// decodes a report of every datapoint, including those read as several properties, writes
/// every writable datapoint and write alias, and sends with its definition's command.
#[tokio::test]
async fn legacy_converters_read_and_write_through_the_gateway() {
    for (manufacturer, model, upstream) in [
        // Lookups, Boolean settings and numbers (`tuya_alecto_smoke`).
        ("_TZE200_qtbrwrfv", "TS0601", "SMART-SMOKE10"),
        // Meaning by manufacturer name (`tuya_air_quality`): PM2.5 with a valid range and CO2
        // on 22; formaldehyde and VOC in hundredths and tenths on another name.
        (
            "_TZE200_dwcarsat",
            "TS0601",
            "TS0601_smart_air_house_keeper",
        ),
        ("_TZE200_ryfmq5rl", "TS0601", "TS0601_air_quality_sensor"),
        // Settings written as values multiplied back (`nous_lcd_temperature_humidity_sensor`).
        ("_TZE200_lve3dvpy", "TS0601", "SZ-T04"),
        // Power type and battery from one datapoint, melody as an enum (`neo_t_h_alarm`).
        ("_TZE200_d0yu2xgi", "TS0601", "NAS-AB02B0"),
        // Inverted alarm enables written as enums (`R7049_status`).
        ("_TZE200_aycxwiau", "TS0601", "R7049"),
        // One action property from six datapoints (`tuya_remote`).
        ("_TZE200_2m38mh6k", "TS0601", "SS9600ZB"),
        // Enum settings written with sendData (`ZB006X_settings`, a TS110F).
        ("_TZ3210_lfbz816s", "TS110F", "ZB006-X"),
        // A dimmer matched by its Zigbee model alone, written through write aliases
        // (`tuya_dimmer`).
        ("zeesm emulator", "gq8b1uv", "gq8b1uv"),
    ] {
        let (w, component, _simulation) =
            entry_reads_and_writes(manufacturer, model, upstream).await;
        // The legacy writers of this definition send with sendData (0x04).
        if upstream == "ZB006-X" {
            let done = execute(
                &w,
                "component",
                &component,
                "tuya.set",
                json!({"control_mode": "both"}),
            )
            .await;
            assert_eq!(done["status"], "succeeded", "{done}");
            assert_eq!(done["result"]["command"], 4, "{done}");
        }
    }
}

/// The dimmer's write aliases map their ranges onto the device's 0-1,000 level as upstream
/// `tuya_dimmer_level` does, while reports read 10-1,000 as brightness 0-254.
#[test]
fn legacy_dimmer_levels_follow_upstream_ranges() {
    let device = zeesm::tuya::device("zeesm emulator", "gq8b1uv").unwrap();
    let alias = |name: &str| {
        device
            .write_aliases
            .iter()
            .find(|a| a.name == name)
            .unwrap_or_else(|| panic!("{name}"))
    };
    let raw = |name: &str, value: Value| alias(name).encode(&value).unwrap();
    assert_eq!(raw("brightness", json!(254)), 1000);
    assert_eq!(raw("brightness", json!(127)), 500);
    assert_eq!(raw("brightness_percent", json!(50)), 500);
    assert_eq!(raw("min_brightness", json!(1)), 0);
    assert_eq!(raw("max_brightness", json!(255)), 1000);
    assert_eq!(raw("level", json!(730)), 730);
    assert!(alias("brightness").encode(&json!(255)).is_err());
    assert_eq!(alias("max_brightness").dp, 5);
    let reader = device.datapoint(3).unwrap();
    let read = |raw: i64| reader.decode_all(&json!(raw));
    assert_eq!(
        read(1000),
        vec![("brightness", json!(254)), ("level", json!(1000))]
    );
    assert_eq!(
        read(10),
        vec![("brightness", json!(0)), ("level", json!(10))]
    );
}

/// Thermostats whose system mode combines a power and a mode datapoint, their schedule
/// triples, a lookup that also publishes the switch state, a nameless press converter of a
/// device file and a named raw byte (tools/tuya/composite.py, tools/tuya/inline.py).
#[tokio::test]
async fn combined_thermostat_modes_and_converter_objects_read_and_write_through_the_gateway() {
    let (thermostat, manufacturer) = ts0601("E40");
    let (w, id, component, simulation) = tuya_world(thermostat, manufacturer).await;
    report(&simulation, &[(2, json!(1))]);
    states(
        &w,
        &id,
        &component,
        &[
            ("system_mode", json!("cool")),
            ("system_mode_device", json!("cool")),
        ],
    )
    .await;
    report(&simulation, &[(1, json!(false))]);
    states(&w, &id, &component, &[("system_mode", json!("off"))]).await;
    // A mode reported while the device is off is kept, and the device stays off.
    report(&simulation, &[(2, json!(0))]);
    states(
        &w,
        &id,
        &component,
        &[
            ("system_mode_device", json!("heat")),
            ("system_mode", json!("off")),
        ],
    )
    .await;
    report(&simulation, &[(1, json!(true))]);
    states(&w, &id, &component, &[("system_mode", json!("heat"))]).await;
    // The device answers a mode with its power and mode datapoints.
    for (mode, kept) in [("cool", "cool"), ("off", "cool"), ("heat", "heat")] {
        let done = execute(
            &w,
            "component",
            &component,
            "tuya.set",
            json!({"system_mode": mode}),
        )
        .await;
        assert_eq!(done["status"], "succeeded", "{done}");
        states(
            &w,
            &id,
            &component,
            &[
                ("system_mode", json!(mode)),
                ("system_mode_device", json!(kept)),
            ],
        )
        .await;
    }
    refused(&w, &component, json!({"system_mode": "dry"})).await;
    refused(&w, &component, json!({"system_mode_device": "heat"})).await;
    drop(w);

    // Twelve schedule transitions and a Boolean preset.
    let (thermostat, manufacturer) = ts0601("ST001");
    let (w, id, component, simulation) = tuya_world(thermostat, manufacturer).await;
    let schedule = (0..12u8)
        .map(|i| format!("{:02x}1e{:02x}", 6 + i, 40 + i))
        .collect::<String>();
    let text = (0..12u8)
        .map(|i| format!("{:02}:30/{}", 6 + i, halves(40 + i)))
        .collect::<Vec<_>>()
        .join(" ");
    report(&simulation, &[(101, json!(schedule)), (103, json!(true))]);
    states(
        &w,
        &id,
        &component,
        &[
            ("schedule", json!(text)),
            ("schedule_text", json!(text)),
            ("preset", json!("manual")),
        ],
    )
    .await;
    let written = text.replace("06:30/20", "05:45/18.5");
    let done = execute(
        &w,
        "component",
        &component,
        "tuya.set",
        json!({"schedule_text": written, "preset": "auto"}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    states(
        &w,
        &id,
        &component,
        &[
            ("schedule", json!(written)),
            ("schedule_text", json!(written)),
            ("preset", json!("auto")),
        ],
    )
    .await;
    refused(
        &w,
        &component,
        json!({"schedule_text": "06:30/20 07:30/21"}),
    )
    .await;
    drop(w);

    // A switch-on time that also reads the relay state.
    let (switch, manufacturer) = ts0601("ZBS16");
    let (w, id, component, simulation) = tuya_world(switch, manufacturer).await;
    report(&simulation, &[(102, json!(2))]);
    states(
        &w,
        &id,
        &component,
        &[
            ("switch_on_time", json!("60 minutes")),
            ("state", json!("ON")),
        ],
    )
    .await;
    report(&simulation, &[(102, json!(0))]);
    states(
        &w,
        &id,
        &component,
        &[("switch_on_time", json!("off")), ("state", json!("OFF"))],
    )
    .await;
    let done = execute(
        &w,
        "component",
        &component,
        "tuya.set",
        json!({"switch_on_time": "on"}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    states(
        &w,
        &id,
        &component,
        &[("switch_on_time", json!("on")), ("state", json!("ON"))],
    )
    .await;
    drop(w);

    // A press read as the action and the scene switch setting, which is written alone.
    let (sensor, manufacturer) = ts0601("B08LRT-Z10T");
    let (w, id, component, simulation) = tuya_world(sensor, manufacturer).await;
    report(&simulation, &[(104, json!(1))]);
    states(
        &w,
        &id,
        &component,
        &[
            ("action", json!("double_click")),
            ("scene_switch", json!("double_click")),
        ],
    )
    .await;
    let done = execute(
        &w,
        "component",
        &component,
        "tuya.set",
        json!({"scene_switch": "long_press"}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    states(
        &w,
        &id,
        &component,
        &[("scene_switch", json!("long_press"))],
    )
    .await;
    refused(&w, &component, json!({"action": "single_click"})).await;
    drop(w);

    // A mode kept in the first byte of a raw datapoint.
    let (thermostat, manufacturer) = ts0601("HY607W-3A");
    let (w, id, component, simulation) = tuya_world(thermostat, manufacturer).await;
    report(&simulation, &[(128, json!("03"))]);
    states(
        &w,
        &id,
        &component,
        &[("mode_state", json!("temp_override"))],
    )
    .await;
    let done = execute(
        &w,
        "component",
        &component,
        "tuya.set",
        json!({"mode_state": "auto"}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    states(&w, &id, &component, &[("mode_state", json!("auto"))]).await;
    refused(&w, &component, json!({"mode_state": "boost"})).await;
}

/// Half degrees as the schedule text prints them.
fn halves(v: u8) -> String {
    if v.is_multiple_of(2) {
        (v / 2).to_string()
    } else {
        format!("{}.5", v / 2)
    }
}
