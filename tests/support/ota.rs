use super::*;
use sha2::{Digest, Sha256};

/// Independently built Zigbee OTA file: 56-byte header plus one upgrade-image element.
pub(super) fn image(manufacturer: u16, kind: u16, version: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = 0x0BEE_F11Eu32.to_le_bytes().to_vec();
    out.extend(0x0100u16.to_le_bytes());
    out.extend(56u16.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend(manufacturer.to_le_bytes());
    out.extend(kind.to_le_bytes());
    out.extend(version.to_le_bytes());
    out.extend(2u16.to_le_bytes());
    let mut name = [0u8; 32];
    name[..12].copy_from_slice(b"fixture fw 5");
    out.extend(name);
    out.extend((56 + 6 + payload.len() as u32).to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend((payload.len() as u32).to_le_bytes());
    out.extend(payload);
    out
}
async fn upload(w: &World, bytes: &[u8]) -> String {
    let response = w
        .client
        .post(format!("{}/api/v1/artifacts", w.url))
        .bearer_auth(&w.token)
        .header("content-type", "application/octet-stream")
        .header("x-zeesm-artifact-kind", "ota")
        .header("x-zeesm-artifact-length", bytes.len())
        .header(
            "x-zeesm-artifact-sha256",
            hex::encode(Sha256::digest(bytes)),
        )
        .body(bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201);
    response.json::<Value>().await.unwrap()["artifact_id"]
        .as_str()
        .unwrap()
        .into()
}
pub(super) async fn switch_resource(w: &World) -> String {
    w.component().await.0
}
async fn start_update(
    w: &World,
    resource: &str,
    artifact: &str,
    extra: Value,
) -> reqwest::Response {
    let mut arguments = json!({"artifact_id":artifact});
    for (k, v) in extra.as_object().unwrap() {
        arguments[k] = v.clone();
    }
    let mut body = request("resource", resource, "device.ota.update", arguments);
    body["expected_revision"] =
        w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
    body["timeout_ms"] = json!(120_000);
    w.submit(&body).await
}
pub(super) async fn finish(w: &World, id: &str) -> Value {
    for _ in 0..600 {
        let op = w.get(&format!("/api/v1/operations/{id}")).await;
        if !["queued", "running"].contains(&op["status"].as_str().unwrap()) {
            return op;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("OTA operation did not finish");
}
async fn update(w: &World, bytes: &[u8], extra: Value) -> Value {
    let artifact = upload(w, bytes).await;
    let resource = switch_resource(w).await;
    let response = start_update(w, &resource, &artifact, extra).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let id = response.json::<Value>().await.unwrap()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    finish(w, &id).await
}

#[tokio::test]
async fn ota_update_transfers_validated_image_confirms_version_and_reinterviews() {
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    let w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &["--ota-received", received.to_str().unwrap()],
    )
    .await;
    let payload: Vec<u8> = (0..700u32).map(|i| (i * 7 % 251) as u8).collect();
    let bytes = image(0x1234, 0x5678, 0x0100_0005, &payload);
    let artifact = upload(&w, &bytes).await;
    let resource = switch_resource(&w).await;
    let response = start_update(&w, &resource, &artifact, json!({})).await;
    let id = response.json::<Value>().await.unwrap()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Progress is observable while blocks are served at the background share.
    let mut stages = std::collections::BTreeSet::new();
    let op = loop {
        let op = w.get(&format!("/api/v1/operations/{id}")).await;
        if let Some(stage) = op["progress"]["stage"].as_str() {
            stages.insert(stage.to_owned());
        }
        if !["queued", "running"].contains(&op["status"].as_str().unwrap()) {
            break op;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    };
    assert!(stages.contains("transferring"), "{stages:?}");
    assert_eq!(op["status"], "succeeded", "{op}");
    let result = &op["result"];
    assert_eq!(result["image"]["file_version"], 0x0100_0005);
    assert_eq!(
        result["image"]["sha256"],
        hex::encode(Sha256::digest(&bytes))
    );
    assert_eq!(result["previous_file_version"], 0x0100_0000);
    assert_eq!(result["file_version"], 0x0100_0005);
    assert_eq!(result["confirmation"], "device_query");
    assert_eq!(op["progress"]["stage"], "complete");
    let kinds: Vec<_> = op["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_owned())
        .collect();
    assert!(kinds.contains(&"image_validated".into()), "{kinds:?}");
    assert!(kinds.contains(&"image_notify".into()), "{kinds:?}");
    // The device received exactly the validated bytes.
    assert_eq!(std::fs::read(&received).unwrap(), bytes);
    let reinterview = result["reinterview"]["operation_id"].as_str().unwrap();
    assert_eq!(finish(&w, reinterview).await["status"], "succeeded");
    // Ordinary control continues after the update.
    let (_, component) = w.component().await;
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn ota_update_serves_whole_image_pages_through_the_radio_queue() {
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    // This client asks for 256-byte Image Pages and fails unless each page arrives whole.
    let w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &[
            "--ota-mode",
            "page",
            "--ota-received",
            received.to_str().unwrap(),
        ],
    )
    .await;
    let payload: Vec<u8> = (0..1100u32).map(|i| (i * 11 % 253) as u8).collect();
    let bytes = image(0x1234, 0x5678, 0x0100_0006, &payload);
    let op = update(&w, &bytes, json!({})).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["file_version"], 0x0100_0006);
    assert_eq!(op["result"]["confirmation"], "device_query");
    assert_eq!(std::fs::read(&received).unwrap(), bytes);
}

#[tokio::test]
async fn ota_update_rejects_invalid_inapplicable_and_downgrade_images_without_transfer() {
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    let w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &["--ota-received", received.to_str().unwrap()],
    )
    .await;
    let mut corrupt = image(0x1234, 0x5678, 0x0100_0005, &[1; 64]);
    corrupt[0] ^= 0xff;
    let op = update(&w, &corrupt, json!({})).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "image_invalid");
    let op = update(&w, &image(0x4321, 0x5678, 0x0100_0005, &[1; 64]), json!({})).await;
    assert_eq!(op["error"]["code"], "image_not_applicable", "{op}");
    let op = update(&w, &image(0x1234, 0x5678, 0x0000_0001, &[1; 64]), json!({})).await;
    assert_eq!(op["error"]["code"], "downgrade_refused", "{op}");
    let op = update(&w, &image(0x1234, 0x5678, 0x0100_0000, &[1; 64]), json!({})).await;
    assert_eq!(op["error"]["code"], "already_current", "{op}");
    assert!(!received.exists(), "no image bytes were offered");
    // An explicit downgrade is transferred and confirmed.
    let older = image(0x1234, 0x5678, 0x0000_0001, &[3; 64]);
    let op = update(&w, &older, json!({"allow_downgrade":true})).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(std::fs::read(&received).unwrap(), older);
}

#[tokio::test]
async fn ota_update_reports_device_rejection_and_failed_apply() {
    for (mode, status, code) in [
        ("reject", "failed", "device_rejected_image"),
        ("no-apply", "failed", "upgrade_not_applied"),
    ] {
        let w = World::start_extra(false, 0, 2, 0, false, &["--ota-mode", mode]).await;
        let op = update(
            &w,
            &image(0x1234, 0x5678, 0x0100_0005, &[5; 120]),
            json!({}),
        )
        .await;
        assert_eq!(op["status"], status, "{mode}: {op}");
        assert_eq!(op["error"]["code"], code, "{mode}: {op}");
    }
}

#[tokio::test]
async fn ota_update_is_exclusive_per_network_and_stop_interrupts_it() {
    let w = World::start_extra(false, 0, 2, 0, false, &["--ota-mode", "stall"]).await;
    let artifact = upload(&w, &image(0x1234, 0x5678, 0x0100_0005, &[9; 600])).await;
    let resource = switch_resource(&w).await;
    let response = start_update(&w, &resource, &artifact, json!({})).await;
    assert_eq!(response.status(), 202);
    let id = response.json::<Value>().await.unwrap()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // A second transfer on the same network is refused while the first is active.
    let busy = start_update(&w, &resource, &artifact, json!({})).await;
    assert_eq!(busy.status(), 409);
    assert_eq!(busy.json::<Value>().await.unwrap()["code"], "ota_busy");
    for _ in 0..100 {
        let op = w.get(&format!("/api/v1/operations/{id}")).await;
        if op["progress"]["stage"] == "transferring" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    // Ordinary control keeps working while the transfer holds its background share.
    let (_, component) = w.component().await;
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
    let mut stop = request("network", NETWORK, "network.stop", json!({}));
    stop["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    stop["timeout_ms"] = json!(20_000);
    let response = w.submit(&stop).await;
    assert_eq!(response.status(), 202);
    let op = finish(&w, &id).await;
    assert_eq!(op["status"], "unknown", "{op}");
    assert_eq!(op["error"]["code"], "network_stopped");
}

async fn cancel(w: &World, id: &str) -> Value {
    let response = w
        .client
        .post(format!("{}/api/v1/operations/{id}/cancel", w.url))
        .bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let receipt: Value = response.json().await.unwrap();
    w.get(&format!(
        "/api/v1/operations/{}",
        receipt["operation_id"].as_str().unwrap()
    ))
    .await
}
async fn wait_stage(w: &World, id: &str, stage: &str) {
    for _ in 0..400 {
        if w.get(&format!("/api/v1/operations/{id}")).await["progress"]["stage"] == stage {
            return;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    panic!("OTA operation never reached {stage}");
}

#[tokio::test]
async fn ota_cancellation_stops_a_transfer_but_not_an_accepted_image() {
    let w = World::start(false).await;
    let resource = switch_resource(&w).await;
    let artifact = upload(&w, &image(0x1234, 0x5678, 0x0100_0005, &[3; 2400])).await;
    let response = start_update(&w, &resource, &artifact, json!({})).await;
    let id = response.json::<Value>().await.unwrap()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    wait_stage(&w, &id, "transferring").await;
    let receipt = cancel(&w, &id).await;
    assert_eq!(receipt["result"]["cancelled"], true, "{receipt}");
    let op = finish(&w, &id).await;
    assert_eq!(op["status"], "cancelled", "{op}");
    assert_eq!(op["error"]["code"], "cancelled");
    assert_eq!(op["progress"]["stage"], "not_applied");
    // The network is free for another transfer immediately.
    let again = start_update(&w, &resource, &artifact, json!({})).await;
    assert_eq!(again.status(), 202, "{}", again.text().await.unwrap());
    let again = again.json::<Value>().await.unwrap()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(finish(&w, &again).await["status"], "succeeded");

    // Once the device has accepted the image, cancellation is refused.
    let w = World::start_extra(false, 0, 2, 0, false, &["--ota-mode", "no-apply"]).await;
    let resource = switch_resource(&w).await;
    let artifact = upload(&w, &image(0x1234, 0x5678, 0x0100_0005, &[3; 600])).await;
    let response = start_update(&w, &resource, &artifact, json!({})).await;
    let id = response.json::<Value>().await.unwrap()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    wait_stage(&w, &id, "confirming_version").await;
    let receipt = cancel(&w, &id).await;
    assert_eq!(receipt["result"]["cancelled"], false, "{receipt}");
    let op = w.get(&format!("/api/v1/operations/{id}")).await;
    assert_eq!(op["status"], "running", "{op}");
}

/// Upload `bytes` and update the emulator's first device within `timeout_ms`.
async fn update_within(w: &World, bytes: &[u8], timeout_ms: u64) -> Value {
    let artifact = upload(w, bytes).await;
    let resource = switch_resource(w).await;
    let mut body = request(
        "resource",
        &resource,
        "device.ota.update",
        json!({"artifact_id":artifact}),
    );
    body["expected_revision"] =
        w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
    body["timeout_ms"] = json!(timeout_ms);
    let response = w.submit(&body).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let id = response.json::<Value>().await.unwrap()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    finish(w, &id).await
}
/// What the emulator's OTA client sent and heard, once `ready` holds: it rewrites its trace
/// file whole when it falls asleep and when it stops.
async fn client_trace(path: &std::path::Path, ready: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..200 {
        if let Ok(bytes) = std::fs::read(path) {
            let trace: Value = serde_json::from_slice(&bytes).unwrap();
            if ready(&trace) {
                return trace;
            }
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    panic!(
        "the OTA client's trace did not reach the expected state: {:?}",
        std::fs::read_to_string(path)
    );
}
fn count(value: &Value) -> u64 {
    value.as_u64().unwrap()
}

#[tokio::test]
async fn ota_update_reaches_a_sleepy_device_that_misses_frames_and_sleeps_mid_transfer() {
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    let trace = dir.path().join("trace.json");
    // The device hears its parent only when it polls, every 250 ms; a fifth of its requests
    // and of the replies to them are lost; it sleeps for two seconds once it holds half the
    // image and then asks for the next block.
    let w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &[
            "--ota-received",
            received.to_str().unwrap(),
            "--ota-trace",
            trace.to_str().unwrap(),
            "--ota-poll-ms",
            "250",
            "--ota-loss-percent",
            "20",
            "--ota-loss-seed",
            "5",
            "--ota-sleep-ms",
            "2000",
            "--ota-timeout-ms",
            "1000",
            "--ota-attempts",
            "8",
        ],
    )
    .await;
    let payload: Vec<u8> = (0..400u32).map(|i| (i * 13 % 251) as u8).collect();
    let bytes = image(0x1234, 0x5678, 0x0100_0005, &payload);
    let op = update_within(&w, &bytes, 120_000).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["file_version"], 0x0100_0005);
    assert_eq!(std::fs::read(&received).unwrap(), bytes);
    let trace = client_trace(&trace, |t| t["completed"] == true).await;
    // Frames were lost both ways, and the device slept in the middle of the transfer.
    assert!(count(&trace["lost_requests"]) > 0, "{trace}");
    assert!(count(&trace["lost_replies"]) > 0, "{trace}");
    assert_eq!(trace["slept_ms"], 2000);
    assert!(
        count(&trace["slept_at"]) >= bytes.len() as u64 / 2,
        "{trace}"
    );
    // Every block request that reached the gateway was answered, and each block the device
    // asked for again after missing its reply is counted as repeated.
    let transfer = &op["result"]["transfer"];
    let (blocks, waits) = (count(&transfer["blocks"]), count(&transfer["waits"]));
    assert_eq!(
        blocks + waits,
        count(&trace["block_requests_delivered"]),
        "{transfer} {trace}"
    );
    assert_eq!(
        count(&transfer["repeated_blocks"]),
        blocks - count(&trace["block_offsets"]),
        "{transfer} {trace}"
    );
    assert!(
        count(&transfer["repeated_blocks"]) > 0,
        "{transfer} {trace}"
    );
    assert_eq!(transfer["sent_bytes"], bytes.len());
    assert_eq!(transfer["pages"], 0);
}

#[tokio::test]
async fn ota_update_reports_how_far_a_device_got_that_stopped_hearing_the_gateway() {
    let dir = tempfile::tempdir().unwrap();
    let trace = dir.path().join("trace.json");
    // From byte 192 on the device hears nothing (its requests still arrive); it tries each
    // request four times and then abandons the download.
    let w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &[
            "--ota-trace",
            trace.to_str().unwrap(),
            "--ota-poll-ms",
            "250",
            "--ota-deaf-after",
            "192",
            "--ota-attempts",
            "4",
            "--ota-timeout-ms",
            "400",
        ],
    )
    .await;
    let bytes = image(0x1234, 0x5678, 0x0100_0005, &[6; 400]);
    let op = update_within(&w, &bytes, 6_000).await;
    let trace = client_trace(&trace, |t| t["gave_up_at"].is_u64()).await;
    assert_eq!(trace["gave_up_at"], 192, "{trace}");
    assert_eq!(trace["retries"], 3, "{trace}");
    assert_eq!(trace["completed"], false);
    // The outcome is unknown, not failed: the gateway sent the block at 192 four times and
    // cannot know that none arrived.
    assert_eq!(op["status"], "unknown", "{op}");
    assert_eq!(op["error"]["code"], "transfer_interrupted");
    assert_eq!(
        op["error"]["message"],
        format!(
            "The transfer did not finish before the deadline, after 240 of {} bytes were sent; the device may resume with a fresh request.",
            bytes.len()
        )
    );
    assert_eq!(op["progress"]["stage"], "not_applied");
    let transfer = &op["result"]["transfer"];
    assert_eq!(
        [
            &transfer["sent_bytes"],
            &transfer["blocks"],
            &transfer["repeated_blocks"],
            &transfer["waits"]
        ],
        [&json!(240), &json!(8), &json!(3), &json!(0)],
        "{transfer}"
    );
    assert!(transfer["last_request_at"].is_string(), "{transfer}");
}

#[tokio::test]
async fn ota_update_serves_image_pages_to_a_device_that_misses_page_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    let trace = dir.path().join("trace.json");
    // The device asks for 256-byte pages at its 250 ms poll interval and loses three in ten of
    // the blocks that follow each page's first one; at a gap it drops the rest of the page
    // and asks again from the gap at once, while the gateway may still be sending it.
    let w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &[
            "--ota-mode",
            "page",
            "--ota-received",
            received.to_str().unwrap(),
            "--ota-trace",
            trace.to_str().unwrap(),
            "--ota-poll-ms",
            "250",
            "--ota-page-loss-percent",
            "30",
            "--ota-loss-seed",
            "7",
        ],
    )
    .await;
    let payload: Vec<u8> = (0..700u32).map(|i| (i * 17 % 241) as u8).collect();
    let bytes = image(0x1234, 0x5678, 0x0100_0006, &payload);
    let op = update_within(&w, &bytes, 120_000).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(std::fs::read(&received).unwrap(), bytes);
    let trace = client_trace(&trace, |t| t["completed"] == true).await;
    assert!(count(&trace["lost_page_blocks"]) > 0, "{trace}");
    assert!(count(&trace["page_rerequests"]) > 0, "{trace}");
    // Every page request that reached the gateway was answered, also the ones that came while
    // the rest of a page was on its way: with its first block or with WAIT_FOR_DATA.
    let transfer = &op["result"]["transfer"];
    let (pages, waits) = (count(&transfer["pages"]), count(&transfer["waits"]));
    assert_eq!(pages, count(&trace["pages_answered"]), "{transfer} {trace}");
    assert_eq!(waits, count(&trace["waits_received"]), "{transfer} {trace}");
    assert_eq!(
        pages + waits,
        count(&trace["page_requests_delivered"]),
        "{transfer} {trace}"
    );
    assert_eq!(
        [&transfer["blocks"], &transfer["repeated_blocks"]],
        [&json!(0), &json!(0)]
    );
    assert_eq!(transfer["sent_bytes"], bytes.len());
}
