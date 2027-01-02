//! Touchlink on the host stack against the RCP emulator's Touchlink light
//! (src/bin/fixtures/touchlink.rs), which listens on channel 20 for the Inter-PAN frames the
//! host builds and sends with the radio co-processor's raw transmit. The emulated radio
//! receives only on the channel it was moved to, so device traffic that works after a
//! Touchlink operation shows the radio is back on the network's channel.
use super::management_tests::{joined, light, switched};
use super::*;

const LIGHT: &str = "0x0017880100abcdef";
/// Each move of the radio (`channel N`), as the light's audit file records it once the radio
/// carries frames; the last one returns to the network's channel 15.
const RESTORED: &str = "channel 15";

fn audit(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}
fn kinds(operation: &Value) -> Vec<&str> {
    operation["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect()
}
/// Run a Touchlink operation with a 60-second deadline, naming the network's revision.
async fn touchlink(w: &World, action: &str, arguments: Value) -> Value {
    w.execute_within("network", NETWORK, action, arguments, 60_000)
        .await
}
async fn post(w: &World, path: &str, body: &Value) -> reqwest::Response {
    w.client
        .post(format!("{}/api/v1/{path}", w.url))
        .bearer_auth(&w.token)
        .json(body)
        .send()
        .await
        .unwrap()
}
fn request(action: &str, arguments: Value) -> Value {
    json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),
        "target":{"kind":"network","id":NETWORK},"action":action,"arguments":arguments,"timeout_ms":60000})
}

#[tokio::test]
async fn host_stack_touchlink_scans_identifies_and_resets_and_returns_to_its_channel() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("touchlink.log");
    let w = World::start_with(
        "light",
        &[
            "--touchlink-target",
            "20",
            "--touchlink-audit",
            log.to_str().unwrap(),
        ],
    )
    .await;
    let devices = joined(&w, 1).await;
    let router = light(&devices);
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(network["capabilities"]["touchlink"], true, "{network}");
    let actions = w
        .get(&format!("actions?target_kind=network&target_id={NETWORK}"))
        .await;
    for name in [
        "network.touchlink.scan",
        "network.touchlink.identify",
        "network.touchlink.reset",
        "network.touchlink.hue_reset",
    ] {
        let action = actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["action"] == name)
            .unwrap_or_else(|| panic!("{name} not listed"));
        assert_eq!(action["available"], true, "{action}");
    }

    let scan = touchlink(&w, "network.touchlink.scan", json!({})).await;
    assert_eq!(scan["status"], "succeeded", "{scan}");
    let result = &scan["result"];
    assert_eq!(result["complete"], true);
    assert_eq!(result["channels_scanned"].as_array().unwrap().len(), 16);
    assert_eq!(result["network_channel"], 15);
    assert_eq!(result["channel_restored"], true);
    assert_eq!(result["truncated"], 0);
    let found = result["devices"].as_array().unwrap();
    assert_eq!(found.len(), 1, "{result}");
    let target = &found[0];
    assert_eq!(target["ieee"], LIGHT);
    assert_eq!(target["channel"], 20);
    assert_eq!(target["factory_new"], false);
    assert_eq!(target["logical_type"], "router");
    assert_eq!(
        (
            target["pan_id"].as_u64(),
            target["network_address"].as_u64()
        ),
        (Some(0x5a5a), Some(0x4b1d))
    );
    assert_eq!(
        (
            target["endpoint"].as_u64(),
            target["profile_id"].as_u64(),
            target["device_id"].as_u64()
        ),
        (Some(11), Some(0xc05e), Some(0x0210))
    );
    // The radio co-processor reports both the link quality and the signal strength.
    assert_eq!(
        (target["lqi"].as_u64(), target["rssi_dbm"].as_i64()),
        (Some(200), Some(-50))
    );
    assert_eq!(kinds(&scan), ["protocol_response"]);
    let lines = audit(&log);
    // Primary channels first, then the rest in order, then back to the network's channel.
    let moves: Vec<&String> = lines.iter().filter(|l| l.starts_with("channel")).collect();
    let expected: Vec<String> = [
        11, 15, 20, 25, 12, 13, 14, 16, 17, 18, 19, 21, 22, 23, 24, 26, 15,
    ]
    .iter()
    .map(|c| format!("channel {c}"))
    .collect();
    assert_eq!(moves, expected.iter().collect::<Vec<_>>(), "{lines:?}");
    assert!(lines.contains(&"scan channel=20 to=Broadcast".to_owned()));
    assert!(lines.contains(&"scan channel=11 to=Broadcast".to_owned()));
    switched(&w, &router, true).await;

    let identify = touchlink(
        &w,
        "network.touchlink.identify",
        json!({"ieee":LIGHT,"channel":20,"duration":5}),
    )
    .await;
    assert_eq!(identify["status"], "succeeded", "{identify}");
    assert_eq!(identify["result"]["responded"], true);
    assert!(
        audit(&log).contains(
            &"identify channel=20 to=Ieee(6623462351949295) seconds=5 accepted=true".to_owned()
        ),
        "{:?}",
        audit(&log)
    );
    assert_eq!(audit(&log).last().unwrap(), RESTORED);

    // A reset must name the network's revision; nothing is sent without it.
    let refused = post(
        &w,
        "operations",
        &request(
            "network.touchlink.reset",
            json!({"ieee":LIGHT,"channel":20}),
        ),
    )
    .await;
    assert_eq!(refused.status(), 428);
    assert!(!audit(&log).iter().any(|l| l.starts_with("reset")));
    let reset = touchlink(
        &w,
        "network.touchlink.reset",
        json!({"ieee":LIGHT,"channel":20}),
    )
    .await;
    assert_eq!(reset["status"], "succeeded", "{reset}");
    assert_eq!(reset["result"]["transmitted"], true);
    // The light answers the follow-up scan as factory new.
    assert_eq!(reset["result"]["factory_new"], true, "{reset}");
    assert_eq!(kinds(&reset), ["transmitted", "protocol_response"]);
    assert!(
        audit(&log)
            .contains(&"reset channel=20 to=Ieee(6623462351949295) accepted=true".to_owned())
    );
    assert_eq!(audit(&log).last().unwrap(), RESTORED);
    switched(&w, &router, false).await;

    let hue = touchlink(
        &w,
        "network.touchlink.hue_reset",
        json!({"serial_numbers":["A1B2C3"]}),
    )
    .await;
    assert_eq!(hue["status"], "succeeded", "{hue}");
    assert_eq!(hue["result"]["serial_numbers"], json!(["a1b2c3"]));
    assert_eq!(hue["result"]["channels_sent"].as_array().unwrap().len(), 16);
    assert_eq!(hue["result"]["channels_failed"], json!([]));
    assert_eq!(kinds(&hue), ["transmitted"]);
    let lines = audit(&log);
    assert_eq!(
        lines.iter().filter(|l| l.starts_with("hue_reset")).count(),
        16,
        "{lines:?}"
    );
    assert_eq!(
        lines
            .iter()
            .filter(|l| *l == "factory_new by hue_reset")
            .count(),
        1,
        "{lines:?}"
    );
    let extended = network["coordinator_identity"]["extended_pan_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(lines.contains(&format!(
        "hue_reset channel=20 extended_pan={extended} serials=a1b2c3 sequence=0"
    )));
    assert_eq!(lines.last().unwrap(), RESTORED);
    switched(&w, &router, true).await;

    // After every Touchlink operation the radio still receives what joining needs: the light,
    // told to leave, searches with a beacon request, the coordinator answers with a beacon
    // that permits joining, and the light associates again (the emulated radio filters by
    // channel, receiver, PAN and address as the RCP firmware does).
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    let id = router["id"].as_str().unwrap();
    let leave = w
        .execute_current("resource", id, "device.leave", json!({}))
        .await;
    assert_eq!(leave["status"], "succeeded", "{leave}");
    let mut states = vec![];
    for _ in 0..600 {
        let joined = w.peer(0)["joined"].as_bool().unwrap();
        if states.last() != Some(&joined) {
            states.push(joined);
        }
        if states == [false, true] || states == [true, false, true] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        states.last(),
        Some(&true),
        "the light left and joined again: {states:?}"
    );
    assert!(states.contains(&false), "the light left: {states:?}");
    // A device that left returns through its join interview; the gateway takes commands for it
    // again once that interview has made it available.
    let mut current = Value::Null;
    for _ in 0..1200 {
        current = w.get(&format!("resources/{id}")).await;
        if current["availability"] == "online" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        current["availability"], "online",
        "the light's join interview finished: {current}"
    );
    switched(&w, &router, false).await;
}

#[tokio::test]
async fn host_stack_touchlink_returns_to_its_channel_after_a_failure_and_a_cancellation() {
    let directory = tempfile::tempdir().unwrap();
    // The radio refuses channel 20: the scan fails there, and the radio still returns.
    let log = directory.path().join("failure.log");
    let w = World::start_with(
        "light",
        &[
            "--touchlink-target",
            "20",
            "--touchlink-mode",
            "refuse-20",
            "--touchlink-audit",
            log.to_str().unwrap(),
        ],
    )
    .await;
    let devices = joined(&w, 1).await;
    let router = light(&devices);
    let failed = touchlink(&w, "network.touchlink.scan", json!({})).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    let lines = audit(&log);
    let moves: Vec<&String> = lines
        .iter()
        .filter(|l| l.starts_with("channel") || l.starts_with("refused"))
        .collect();
    assert_eq!(
        moves,
        ["channel 11", "channel 15", "refused channel 20", RESTORED],
        "{lines:?}"
    );
    switched(&w, &router, true).await;
    drop(w);

    // A cancelled scan stops at its next step and returns the radio first; meanwhile a second
    // Touchlink operation on the network is refused.
    let log = directory.path().join("cancel.log");
    let w = World::start_with(
        "light",
        &[
            "--touchlink-target",
            "20",
            "--touchlink-audit",
            log.to_str().unwrap(),
        ],
    )
    .await;
    let devices = joined(&w, 1).await;
    let router = light(&devices);
    let id = w
        .admit(
            "network",
            NETWORK,
            "network.touchlink.scan",
            json!({}),
            60_000,
        )
        .await;
    for _ in 0..200 {
        if w.get(&format!("operations/{id}")).await["status"] == "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let busy = post(
        &w,
        "operations",
        &request(
            "network.touchlink.identify",
            json!({"ieee":LIGHT,"channel":20}),
        ),
    )
    .await;
    assert_eq!(busy.status(), 409);
    let error: Value = busy.json().await.unwrap();
    assert_eq!(error["code"], "touchlink_in_progress");
    let cancel = post(
        &w,
        &format!("operations/{id}/cancel"),
        &json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339()}),
    )
    .await;
    assert!(
        cancel.status().is_success(),
        "{}",
        cancel.text().await.unwrap()
    );
    let done = w.finished(&id).await;
    assert_eq!(done["status"], "cancelled", "{done}");
    assert_eq!(done["error"]["code"], "touchlink_cancelled");
    let lines = audit(&log);
    assert_eq!(lines.last().unwrap(), RESTORED, "{lines:?}");
    assert!(!lines.contains(&"channel 26".to_owned()), "{lines:?}");
    switched(&w, &router, false).await;

    // An absent target is not found and nothing else is sent to it; with the cancelled scan,
    // six starts within a minute were used and a seventh is refused.
    for _ in 0..5 {
        let absent = touchlink(
            &w,
            "network.touchlink.identify",
            json!({"ieee":LIGHT,"channel":25}),
        )
        .await;
        assert_eq!(absent["status"], "failed", "{absent}");
        assert_eq!(absent["error"]["code"], "touchlink_target_not_found");
    }
    assert!(!audit(&log).iter().any(|l| l.starts_with("identify")));
    let limited = post(
        &w,
        "operations",
        &request("network.touchlink.scan", json!({})),
    )
    .await;
    assert_eq!(limited.status(), 429);
    let error: Value = limited.json().await.unwrap();
    assert_eq!(error["code"], "rate_limited", "{error}");
    switched(&w, &router, true).await;
}
