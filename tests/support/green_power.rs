//! Green Power on a coordinator emulator: a switch (src/bin/fixtures/green_power.rs)
//! commissions while pairing is open, is paired with every proxy, and its presses become
//! button events once, whether the coordinator heard them itself or a proxy tunneled them.
//! Duplicates, a wrong MIC and replays (also after a daemon restart) produce nothing; a
//! leave removes the pairing.
use super::*;
use crate::gp_stream as stream;

fn audit(path: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}
/// Submit a resource operation at its current revision.
async fn resource_operation(w: &World, id: &str, action: &str) -> Value {
    let mut body = request("resource", id, action, json!({}));
    body["expected_revision"] = w.get(&format!("/api/v1/resources/{id}")).await["revision"].clone();
    let accepted = w.submit(&body).await;
    w.complete(accepted["operation_id"].as_str().unwrap()).await
}
/// Wait until the switch has pressed and the application heard it, naming what is missing.
async fn heard(w: &World, path: &std::path::Path, id: &str, presses: Value) {
    for _ in 0..100 {
        let pressed = audit(path).iter().any(|r| r["presses"] == presses);
        let signal = w.get(&format!("/api/v1/resources/{id}/signal")).await;
        if pressed && signal["last_heard_at"].is_string() {
            return;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!(
        "presses {presses} not heard: audit {:?}, signal {}, resource {}",
        audit(path),
        w.get(&format!("/api/v1/resources/{id}/signal")).await,
        w.get(&format!("/api/v1/resources/{id}")).await
    );
}
fn actions(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .map(|e| {
            e["data"]["parameters"]["action"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

#[tokio::test]
async fn native_green_power_switch_commissions_presses_and_leaves() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("green-power.jsonl");
    let mut w = World::start_extra(false, &["--green-power", path.to_str().unwrap()]).await;
    let mut socket = stream::connect(&w.url, &w.token).await;
    stream::subscribe(&mut socket, json!({"filter":{"kinds":["event"]}})).await;
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    let mut switch = Value::Null;
    for _ in 0..100 {
        let resources = w.get("/api/v1/resources").await;
        if let Some(found) = resources["items"].as_array().unwrap().iter().find(|r| {
            r["model"] == "GreenPower_2"
                && r["components"].as_array().is_some_and(|c| !c.is_empty())
        }) {
            switch = found.clone();
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    let id = switch["id"].as_str().expect("commissioned switch");
    // Closing pairing ends commissioning, and the switch is pressed: the press the proxy
    // tunneled counts once with the same frame heard directly; the frame with a wrong MIC
    // and the replay of the first press produce nothing.
    let close = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":0}),
        )
        .await;
    assert_eq!(close["status"], "succeeded", "{close}");
    heard(&w, &path, id, json!("first")).await;
    let events = stream::events(&mut socket, 3).await;
    assert_eq!(
        actions(&events),
        ["press_1", "release_1", "press_energy_bar"]
    );
    assert_eq!(switch["name"], "EnOcean Pushbutton transmitter module");
    assert_eq!(switch["manufacturer"], "EnOcean");
    assert_eq!(switch["profile_id"], "standard.green_power");
    let component = &switch["components"][0];
    assert_eq!(component["endpoint"], 242);
    assert_eq!(component["capabilities"][0]["id"], "zeesm.button");
    for event in &events {
        assert_eq!(event["data"]["resource_id"], id);
        assert_eq!(event["data"]["capability"], "zeesm.button");
        assert_eq!(event["data"]["cluster"], 0x21);
        assert_eq!(event["data"]["endpoint"], 242);
    }
    // Commissioning mode with a 60-second window, leaving on the sink's exit, unicast
    // notifications; then one lightweight unicast pairing to the coordinator (0x0000) with
    // the counter and the unwrapped key, although commissioning arrived twice.
    let records = audit(&path);
    assert_eq!(
        records[0],
        json!({"commissioning_mode":true,"options":0x2b,"window":60})
    );
    let pairings: Vec<_> = records.iter().filter(|r| r["pairing"] == "add").collect();
    assert_eq!(pairings.len(), 1, "{records:?}");
    assert_eq!(
        *pairings[0],
        json!({"pairing":"add","mode":3,"sink_short":0,"device_id":2,"level":2,"key_type":4,
            "counter":100,"key_matches":true})
    );
    // The switch presses once more and replays the previous press.
    let close = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":0}),
        )
        .await;
    assert_eq!(close["status"], "succeeded", "{close}");
    assert_eq!(actions(&stream::events(&mut socket, 1).await), ["press_4"]);
    // The key never leaves the private table, which keeps the last counter.
    tokio::time::sleep(Wait::from_millis(1500)).await;
    let table = w
        ._dir
        .path()
        .join("data/green-power")
        .join(format!("{NETWORK}.json"));
    let stored: Value = serde_json::from_slice(&std::fs::read(&table).unwrap()).unwrap();
    assert_eq!(stored["devices"][0]["counter"], 105);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&table).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let interview = w.get(&format!("/api/v1/resources/{id}/interview")).await;
    for text in [switch.to_string(), interview.to_string()] {
        assert!(!text.contains("c0c1c2c3"), "{text}");
    }
    // After a restart the stored counter still refuses the replay, and the switch, which
    // cannot be asked anything, reads as online on the running network.
    w.restart().await;
    assert_eq!(
        w.get(&format!("/api/v1/resources/{id}")).await["availability"],
        "online"
    );
    let mut socket = stream::connect(&w.url, &w.token).await;
    stream::subscribe(&mut socket, json!({"filter":{"kinds":["event"]}})).await;
    let close = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":0}),
        )
        .await;
    assert_eq!(close["status"], "succeeded", "{close}");
    assert_eq!(actions(&stream::events(&mut socket, 1).await), ["press_3"]);
    // An interview returns the commissioning description; a leave removes the pairing.
    let interviewed = resource_operation(&w, id, "device.interview").await;
    assert_eq!(interviewed["status"], "succeeded", "{interviewed}");
    let leave = resource_operation(&w, id, "device.leave").await;
    assert_eq!(leave["status"], "succeeded", "{leave}");
    assert_eq!(leave["result"]["pairing_removed"], true, "{leave}");
    assert_eq!(audit(&path).last().unwrap()["pairing"], "remove");
    let left = w.get(&format!("/api/v1/resources/{id}")).await;
    assert!(left["left_at"].is_string(), "{left}");
    let stored: Value = serde_json::from_slice(&std::fs::read(&table).unwrap()).unwrap();
    assert_eq!(stored["devices"], json!([]));
}

/// A refused or unconfirmed Green Power commissioning broadcast never fails a pairing window
/// or holds it up beyond its two-second wait.
#[tokio::test]
async fn native_green_power_broadcast_failure_never_fails_pairing() {
    for mode in super::GREEN_POWER_FAILURES {
        let w = World::start_extra(false, &["--green-power-broadcast", mode]).await;
        for seconds in [60, 0] {
            let started = std::time::Instant::now();
            let window = w
                .execute(
                    "network",
                    NETWORK,
                    "network.permit_join",
                    json!({"seconds":seconds}),
                )
                .await;
            assert_eq!(window["status"], "succeeded", "{mode}: {window}");
            assert_eq!(
                window["result"]["permit_join_until"].is_string(),
                seconds > 0,
                "{mode}: {window}"
            );
            assert!(
                started.elapsed() < Wait::from_secs(6),
                "{mode}: {:?}",
                started.elapsed()
            );
        }
    }
}
