//! Touchlink through a native driver against the emulator's Touchlink light
//! (src/bin/fixtures/touchlink.rs), shared by the Ember and Z-Stack gateway tests.
use super::*;
pub struct Spec {
    /// The audit line the emulator writes when the radio is back on the network's channel.
    pub restored: &'static str,
    /// Emulator arguments for firmware without Inter-PAN support, where the driver has them.
    pub unavailable: Option<&'static [&'static str]>,
    /// The audit lines of a receive setup the driver makes before the first channel move and
    /// undoes after the radio is back (Ember: a host MAC filter for Touchlink answers).
    pub receive: Option<(&'static str, &'static str)>,
}
const LIGHT: &str = "0x0017880100abcdef";
/// The audit line written last once the procedure has returned the radio to normal.
fn finished(spec: &Spec) -> &'static str {
    spec.receive.map_or(spec.restored, |(_, undone)| undone)
}

async fn finish(w: &World, id: &str) -> Value {
    for _ in 0..600 {
        let operation = w.get(&format!("/api/v1/operations/{id}")).await;
        if !["queued", "running"].contains(&operation["status"].as_str().unwrap()) {
            return operation;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("Touchlink operation did not finish");
}
fn touchlink(action: &str, arguments: Value) -> Value {
    let mut body = request("network", NETWORK, action, arguments);
    body["timeout_ms"] = json!(60000);
    body
}
async fn post(w: &World, path: &str, body: &Value) -> reqwest::Response {
    w.client
        .post(format!("{}{path}", w.url))
        .bearer_auth(&w.token)
        .json(body)
        .send()
        .await
        .unwrap()
}
/// Name the network's current revision, as dangerous requests must.
async fn current(w: &World, body: &mut Value) {
    body["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
}
async fn run(w: &World, body: &Value) -> Value {
    let accepted = w.submit(body).await;
    finish(w, accepted["operation_id"].as_str().unwrap()).await
}
fn audit(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}
/// The relay answers again: the radio is back on the network's channel (the emulator
/// refuses device traffic while it is on another).
async fn relay_answers(w: &World) {
    let resources = w.get("/api/v1/resources").await;
    let output = component(&resources["items"][0], "output");
    let done = w
        .execute("component", output, "switch.set", json!({"on":true}))
        .await;
    assert_eq!(done["status"], "succeeded", "{done}");
}
fn kinds(operation: &Value) -> Vec<&str> {
    operation["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn native_touchlink_scans_identifies_and_resets_the_light_and_returns_to_the_channel() {
    let spec = &super::TOUCHLINK;
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("touchlink.log");
    let w = World::start_extra(
        false,
        &[
            "--touchlink-target",
            "20",
            "--touchlink-audit",
            log.to_str().unwrap(),
        ],
    )
    .await;
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["capabilities"]["touchlink"], true, "{network}");
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=network&target_id={NETWORK}"
        ))
        .await;
    let action = |name: &str| {
        actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["action"] == name)
            .cloned()
            .unwrap()
    };
    for name in [
        "network.touchlink.scan",
        "network.touchlink.identify",
        "network.touchlink.reset",
        "network.touchlink.hue_reset",
    ] {
        assert_eq!(action(name)["available"], true, "{name}");
    }
    assert_eq!(action("network.touchlink.reset")["revision_required"], true);

    let scan = run(&w, &touchlink("network.touchlink.scan", json!({}))).await;
    assert_eq!(scan["status"], "succeeded", "{scan}");
    let result = &scan["result"];
    assert_eq!(result["complete"], true);
    assert_eq!(result["channels_scanned"].as_array().unwrap().len(), 16);
    assert_eq!(result["network_channel"], 15);
    assert_eq!(result["channel_restored"], true);
    assert_eq!(result["truncated"], 0);
    let devices = result["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 1, "{result}");
    let light = &devices[0];
    assert_eq!(light["ieee"], LIGHT);
    assert_eq!(light["channel"], 20);
    assert_eq!(light["factory_new"], false);
    assert_eq!(light["logical_type"], "router");
    assert_eq!(
        (light["pan_id"].as_u64(), light["network_address"].as_u64()),
        (Some(0x5a5a), Some(0x4b1d))
    );
    assert_eq!(light["extended_pan_id"], "0x00abcdef00112233");
    assert_eq!(
        (
            light["endpoint"].as_u64(),
            light["profile_id"].as_u64(),
            light["device_id"].as_u64()
        ),
        (Some(11), Some(0xc05e), Some(0x0210))
    );
    assert!(light["lqi"].is_u64(), "{light}");
    assert_eq!(kinds(&scan), ["protocol_response"]);
    let lines = audit(&log);
    // Primary channels first, then the rest in order, then back to the network's channel.
    let moves: Vec<&String> = lines
        .iter()
        .filter(|l| l.starts_with("channel") || *l == "restore")
        .collect();
    let expected: Vec<String> = [
        11, 15, 20, 25, 12, 13, 14, 16, 17, 18, 19, 21, 22, 23, 24, 26,
    ]
    .iter()
    .map(|c| format!("channel {c}"))
    .chain(std::iter::once(spec.restored.to_owned()))
    .collect();
    assert_eq!(moves, expected.iter().collect::<Vec<_>>(), "{lines:?}");
    if let Some((set, undone)) = spec.receive {
        assert_eq!(lines.first().unwrap(), set, "{lines:?}");
        assert_eq!(lines.last().unwrap(), undone, "{lines:?}");
    }
    assert!(lines.contains(&"scan channel=20 to=Broadcast".to_owned()));
    relay_answers(&w).await;

    let identify = run(
        &w,
        &touchlink(
            "network.touchlink.identify",
            json!({"ieee":LIGHT,"channel":20,"duration":5}),
        ),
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
    assert_eq!(audit(&log).last().unwrap(), finished(spec));

    // A reset that does not name the network's revision is refused before anything is sent.
    let mut reset = touchlink(
        "network.touchlink.reset",
        json!({"ieee":LIGHT,"channel":20}),
    );
    let refused = post(&w, "/api/v1/operations", &reset).await;
    assert_eq!(refused.status(), 428);
    let error: Value = refused.json().await.unwrap();
    assert_eq!(error["code"], "revision_required");
    assert!(!audit(&log).iter().any(|l| l.starts_with("reset")));
    current(&w, &mut reset).await;
    let done = run(&w, &reset).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(done["result"]["transmitted"], true);
    // The light answers the follow-up scan as factory new.
    assert_eq!(done["result"]["factory_new"], true, "{done}");
    assert_eq!(kinds(&done), ["transmitted", "protocol_response"]);
    assert!(
        audit(&log)
            .contains(&"reset channel=20 to=Ieee(6623462351949295) accepted=true".to_owned())
    );
    relay_answers(&w).await;

    let mut hue = touchlink(
        "network.touchlink.hue_reset",
        json!({"serial_numbers":["A1B2C3"]}),
    );
    current(&w, &mut hue).await;
    let done = run(&w, &hue).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    let extended = network["coordinator_identity"]["extended_pan_id"].clone();
    assert_eq!(done["result"]["extended_pan_id"], extended);
    assert_eq!(done["result"]["serial_numbers"], json!(["a1b2c3"]));
    assert_eq!(
        done["result"]["channels_sent"].as_array().unwrap().len(),
        16
    );
    assert_eq!(done["result"]["channels_failed"], json!([]));
    // Nothing answers a Hue reset: the evidence is the transmission alone.
    assert_eq!(kinds(&done), ["transmitted"]);
    // One broadcast per channel; the light acts only on the one sent on its own channel.
    let lines = audit(&log);
    let hue_lines = lines.iter().filter(|l| l.starts_with("hue_reset")).count();
    assert_eq!(hue_lines, 16, "{lines:?}");
    let reset_by_serial = lines
        .iter()
        .filter(|l| *l == "factory_new by hue_reset")
        .count();
    assert_eq!(reset_by_serial, 1, "{lines:?}");
    assert!(lines.contains(&format!(
        "hue_reset channel=20 extended_pan={} serials=a1b2c3 sequence=0",
        extended.as_str().unwrap()
    )));
    assert_eq!(lines.last().unwrap(), finished(spec));

    // Absent targets fail without a reset; two of them use up the six starts per minute.
    for _ in 0..2 {
        let absent = run(
            &w,
            &touchlink(
                "network.touchlink.identify",
                json!({"ieee":LIGHT,"channel":25}),
            ),
        )
        .await;
        assert_eq!(absent["status"], "failed", "{absent}");
        assert_eq!(absent["error"]["code"], "touchlink_target_not_found");
    }
    let limited = post(
        &w,
        "/api/v1/operations",
        &touchlink("network.touchlink.scan", json!({})),
    )
    .await;
    assert_eq!(limited.status(), 429);
    let error: Value = limited.json().await.unwrap();
    assert_eq!(error["code"], "rate_limited", "{error}");
    relay_answers(&w).await;
}

#[tokio::test]
async fn native_touchlink_failure_and_cancellation_return_the_radio_to_its_channel() {
    let spec = &super::TOUCHLINK;
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("failure.log");
    let w = World::start_extra(
        false,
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
    let failed = run(&w, &touchlink("network.touchlink.scan", json!({}))).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    assert_eq!(
        audit(&log).last().unwrap(),
        finished(spec),
        "{:?}",
        audit(&log)
    );
    relay_answers(&w).await;

    let log = directory.path().join("cancel.log");
    let w = World::start_extra(
        false,
        &[
            "--touchlink-target",
            "20",
            "--touchlink-audit",
            log.to_str().unwrap(),
        ],
    )
    .await;
    let accepted = w
        .submit(&touchlink("network.touchlink.scan", json!({})))
        .await;
    let id = accepted["operation_id"].as_str().unwrap();
    for _ in 0..100 {
        if w.get(&format!("/api/v1/operations/{id}")).await["status"] == "running" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    // One Touchlink operation per network at a time.
    let busy = post(
        &w,
        "/api/v1/operations",
        &touchlink(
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
        &format!("/api/v1/operations/{id}/cancel"),
        &json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339_opts(chrono::SecondsFormat::Millis,true)}),
    )
    .await;
    assert!(
        cancel.status().is_success(),
        "{}",
        cancel.text().await.unwrap()
    );
    let receipt: Value = cancel.json().await.unwrap();
    let cancellation = finish(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(cancellation["result"]["cancelled"], true, "{cancellation}");
    let done = finish(&w, id).await;
    assert_eq!(done["status"], "cancelled", "{done}");
    assert_eq!(done["error"]["code"], "touchlink_cancelled");
    let lines = audit(&log);
    assert_eq!(lines.last().unwrap(), finished(spec), "{lines:?}");
    // It stopped before the last channel.
    assert!(!lines.contains(&"channel 26".to_owned()), "{lines:?}");
    relay_answers(&w).await;

    if let Some(arguments) = spec.unavailable {
        let w = World::start_extra(false, arguments).await;
        let done = run(&w, &touchlink("network.touchlink.scan", json!({}))).await;
        assert_eq!(done["status"], "failed", "{done}");
        assert_eq!(done["error"]["code"], "touchlink_unavailable", "{done}");
        relay_answers(&w).await;
    }
}
