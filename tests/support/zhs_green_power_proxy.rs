//! The coordinator as Green Power proxy (Green Power Basic 1.1.2, A.3.5.2.3) for a sink on an
//! emulated router whose GPDs only the coordinator hears (src/bin/fixtures/green_power_sink.rs).
//! Pairings fill the coordinator's Proxy Table, which survives a restart; frames are forwarded
//! once, in lightweight unicast and in derived groupcast with the GPD's alias; repeated,
//! duplicate, forged and replayed frames are not; full unicast is refused; commissioning frames
//! reach the sink that opened commissioning until its pairing; the table is reported; a removed
//! GPD is no longer forwarded.
use super::management_tests::joined;
use super::*;

const SWITCH: u64 = 0x0170_00b2;
const TOGGLE: u64 = 0x0170_00c3;
const NEWCOMER: u64 = 0x0170_00d4;
/// The derived alias and groupcast GroupID of TOGGLE (A.3.6.3.3.1).
const TOGGLE_ALIAS: u64 = 0x00c3;
/// The GPP-GPD link byte of the emulator's -50 dBm, LQI 200 reception.
const LINK: u64 = 30 | 0b11 << 6;

/// Start the emulator's scripted step `name`.
fn cue(w: &World, name: &str) {
    std::fs::write(w.directory.path().join("peers").join(name), b"").unwrap();
}
fn audit(path: &std::path::Path) -> Vec<Value> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    // The sink appends whole lines; one still being written has no newline yet and is read on
    // the next look.
    let complete = text.rfind('\n').map_or("", |end| &text[..end]);
    complete
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}
/// Wait until the sink recorded a line that matches `check`; everything it recorded then.
async fn recorded(
    path: &std::path::Path,
    what: &str,
    check: impl Fn(&Value) -> bool,
) -> Vec<Value> {
    for _ in 0..400 {
        let lines = audit(path);
        if lines.iter().any(&check) {
            return lines;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the sink never recorded {what}: {:?}", audit(path));
}
fn notification(r: &Value, gpd: u64, counter: u64) -> bool {
    r["gpd"] == gpd && r["gpd_counter"] == counter
}
/// The coordinator's Proxy Table file once `check` holds for it.
async fn table_until(w: &World, what: &str, check: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    let path = w
        .directory
        .path()
        .join(format!("data/green-power/{NETWORK}.proxy.json"));
    for _ in 0..400 {
        if let Ok(bytes) = std::fs::read(&path)
            && let Ok(table) = serde_json::from_slice::<Value>(&bytes)
            && let Some(entries) = table["proxies"].as_array()
            && check(entries)
        {
            return entries.clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "the Proxy Table never showed {what}: {:?}",
        std::fs::read_to_string(&path)
    );
}
fn entry(entries: &[Value], gpd: u64) -> Option<&Value> {
    entries.iter().find(|e| e["source"] == gpd)
}

#[tokio::test]
async fn host_stack_forwards_green_power_frames_to_another_sink_as_its_proxy() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sink.jsonl");
    let mut w = World::start_with(
        "light",
        &["--cues", "--green-power-sink", path.to_str().unwrap()],
    )
    .await;
    joined(&w, 1).await;

    // The sink pairs its switch (lightweight unicast) and its toggle switch (derived
    // groupcast); full unicast, which a Basic proxy does not support, is refused.
    cue(&w, "gp-sink-pair");
    let lines = recorded(&path, "the refused full unicast pairing", |r| {
        r["default_response"] == 1
    })
    .await;
    let refusal = lines.iter().find(|r| r["default_response"] == 1).unwrap();
    assert_eq!(refusal["status"], 0x85, "INVALID_FIELD: {refusal}");
    let entries = table_until(&w, "both pairings", |e| e.len() == 2).await;
    let switch = entry(&entries, SWITCH).unwrap();
    assert_eq!(
        (&switch["level"], &switch["key_type"], &switch["counter"]),
        (&json!(2), &json!(4), &json!(200))
    );
    assert_eq!(switch["sinks"].as_array().unwrap().len(), 1);
    let toggle = entry(&entries, TOGGLE).unwrap();
    assert_eq!(
        (&toggle["derived"], &toggle["radius"]),
        (&json!(true), &json!(5))
    );

    // The GPDs send: the switch's press, the same frame again and a forged one; the toggle
    // switch twice with the same MAC sequence number, then with the next.
    cue(&w, "gp-sink-press");
    let lines = recorded(&path, "the toggle switch's second frame", |r| {
        notification(r, TOGGLE, 0x42)
    })
    .await;
    let forwarded: Vec<&Value> = lines
        .iter()
        .filter(|r| r["notification"] == "data")
        .collect();
    assert_eq!(forwarded.len(), 3, "{forwarded:?}");
    // Lightweight unicast without alias: the coordinator's own address, ProxyInfo with the
    // link; level 2, individual key, no bidirectional capability (gpTxQueueFull).
    let press = forwarded[0];
    assert!(notification(press, SWITCH, 201), "{press}");
    assert_eq!(
        (&press["nwk_source"], &press["group"], &press["gpd_command"]),
        (&json!(0), &Value::Null, &json!(0x20))
    );
    assert_eq!(
        press["options"],
        (2 << 6) | (4 << 8) | (1 << 12) | (1 << 14)
    );
    assert_eq!((&press["proxy"], &press["link"]), (&json!(0), &json!(LINK)));
    // Derived groupcast with the alias: NWK source, sequence number and APS counter.
    for (frame, sequence) in [(forwarded[1], 0x41), (forwarded[2], 0x42)] {
        assert!(notification(frame, TOGGLE, sequence), "{frame}");
        assert_eq!(
            (
                &frame["group"],
                &frame["nwk_source"],
                &frame["nwk_sequence"],
                &frame["aps_counter"],
                &frame["radius"]
            ),
            (
                &json!(TOGGLE_ALIAS),
                &json!(TOGGLE_ALIAS),
                &json!(sequence),
                &json!(sequence),
                &json!(5)
            ),
            "{frame}"
        );
        // A notification names the GPD's other pairing modes: it has none.
        assert_eq!(frame["options"].as_u64().unwrap() & 0b11_1000, 0, "{frame}");
    }
    // The advanced counters reach the table before the restart.
    table_until(&w, "the advanced counters", |e| {
        entry(e, SWITCH).is_some_and(|s| s["counter"] == 201)
            && entry(e, TOGGLE).is_some_and(|t| t["counter"] == 0x42)
    })
    .await;

    // After a restart the stored table still forwards, and the stored counter refuses a
    // replay.
    w.restart("stopped").await;
    let started = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.wait_state("ready").await;
    let before = audit(&path).len();
    cue(&w, "gp-sink-press");
    let lines = recorded(&path, "the toggle switch after the restart", |r| {
        notification(r, TOGGLE, 0x43)
    })
    .await;
    let after: Vec<&Value> = lines[before..]
        .iter()
        .filter(|r| r["notification"] == "data")
        .collect();
    assert_eq!(after.len(), 2, "{after:?}");
    assert!(notification(after[0], SWITCH, 203), "{}", after[0]);

    // Commissioning: the sink holds the coordinator in commissioning mode with unicast
    // notifications and exit on the first pairing; a new GPD's commissioning frame reaches
    // it; after the pairing the same frame is not forwarded.
    let before = audit(&path).len();
    cue(&w, "gp-sink-commission");
    let lines = recorded(&path, "the frame after commissioning", |r| {
        notification(r, TOGGLE, 0x60)
    })
    .await;
    let commissioning: Vec<&Value> = lines[before..]
        .iter()
        .filter(|r| r["notification"] == "commissioning")
        .collect();
    assert_eq!(commissioning.len(), 1, "{commissioning:?}");
    let c = commissioning[0];
    assert_eq!(
        (
            &c["gpd"],
            &c["gpd_command"],
            &c["payload"],
            &c["gpd_counter"]
        ),
        (&json!(NEWCOMER), &json!(0xe0), &json!([2, 0]), &json!(0x31))
    );
    assert_eq!(
        (&c["nwk_source"], &c["group"], &c["options"]),
        (&json!(0), &Value::Null, &json!(1 << 11))
    );
    assert_eq!((&c["proxy"], &c["link"]), (&json!(0), &json!(LINK)));
    table_until(&w, "the new GPD", |e| entry(e, NEWCOMER).is_some()).await;

    // The Proxy Table as the sink reads it: three GPDs, from index 0 as many as one frame
    // holds, ordered by SrcID.
    cue(&w, "gp-sink-table");
    let lines = recorded(&path, "the Proxy Table", |r| r["proxy_table"] == 0).await;
    let table = lines.iter().find(|r| r["proxy_table"] == 0).unwrap();
    assert_eq!(
        (
            &table["total"],
            &table["start"],
            &table["count"],
            &table["first_gpd"]
        ),
        (&json!(3), &json!(0), &json!(2), &json!(SWITCH))
    );

    // Removing the switch: its next frame is not forwarded; the toggle switch's still is.
    let before = audit(&path).len();
    cue(&w, "gp-sink-remove");
    let lines = recorded(&path, "the toggle switch after the removal", |r| {
        notification(r, TOGGLE, 0x61)
    })
    .await;
    assert!(
        lines[before..].iter().all(|r| r["gpd"] != SWITCH),
        "{:?}",
        &lines[before..]
    );
    let entries = table_until(&w, "the removal", |e| entry(e, SWITCH).is_none()).await;
    assert_eq!(entries.len(), 2);
}
