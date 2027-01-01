//! Firmware updates reach a sleepy device through a native coordinator's own framing
//! (fixtures/sleepy_ota.rs and sleepy_parent.rs). The device is asleep when the update starts
//! and misses the first Image Notify; it then wakes every 14 s and polls its parent for 1.5 s
//! after each transmission, while its parent keeps a frame for 7.68 s. A notify sent only on
//! the 60-s cadence never reaches it before the 90-s deadline (60 s falls between its listening
//! windows at 56 s and 70 s), so the update must follow one of its frames. The including test
//! crate provides `sleepy_world`, which starts a world with these emulator arguments.
use super::*;
use sha2::{Digest, Sha256};

/// Independently built Zigbee OTA file for the fixture client (manufacturer 0x1234, image type
/// 0x5678).
fn image(version: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = 0x0BEE_F11Eu32.to_le_bytes().to_vec();
    out.extend(0x0100u16.to_le_bytes());
    out.extend(56u16.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend(0x1234u16.to_le_bytes());
    out.extend(0x5678u16.to_le_bytes());
    out.extend(version.to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend([0u8; 32]);
    out.extend((56 + 6 + payload.len() as u32).to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend((payload.len() as u32).to_le_bytes());
    out.extend(payload);
    out
}
/// Stage the image and start the update with a 90-s deadline; the operation ID.
async fn start_update(w: &World, bytes: &[u8]) -> String {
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
    let artifact = response.json::<Value>().await.unwrap()["artifact_id"].clone();
    let resources = w.get("/api/v1/resources").await;
    let resource = resources["items"][0]["id"].as_str().unwrap().to_owned();
    let mut body = request(
        "resource",
        &resource,
        "device.ota.update",
        json!({"artifact_id":artifact}),
    );
    body["expected_revision"] =
        w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
    body["timeout_ms"] = json!(90_000);
    w.submit(&body).await["operation_id"]
        .as_str()
        .unwrap()
        .to_owned()
}
/// The operation once it ended; the 90-s deadline ends every update.
async fn ended(w: &World, id: &str) -> Value {
    let until = std::time::Instant::now() + Wait::from_secs(120);
    while std::time::Instant::now() < until {
        let op = w.get(&format!("/api/v1/operations/{id}")).await;
        if !["queued", "running"].contains(&op["status"].as_str().unwrap()) {
            return op;
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    panic!("the update did not end within its deadline");
}
fn lines(log: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}
/// The log once it holds `line`, waiting at most `seconds`.
async fn logged(log: &std::path::Path, line: &str, seconds: u64) -> Vec<String> {
    let until = std::time::Instant::now() + Wait::from_secs(seconds);
    loop {
        let lines = lines(log);
        if lines.iter().any(|l| l == line) {
            return lines;
        }
        assert!(
            std::time::Instant::now() < until,
            "{line:?} was not logged: {lines:?}"
        );
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
}
fn at(lines: &[String], line: &str) -> usize {
    lines
        .iter()
        .position(|l| l == line)
        .unwrap_or_else(|| panic!("{line:?} missing: {lines:?}"))
}

#[tokio::test]
async fn a_sleepy_device_starts_its_update_right_after_its_next_report() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("sleepy.log");
    let w = sleepy_world(&[
        "--sleepy-ota",
        "report",
        "--sleepy-ota-log",
        log.to_str().unwrap(),
    ])
    .await;
    let started = std::time::Instant::now();
    let id = start_update(&w, &image(0x0100_0007, &(0..150u8).collect::<Vec<_>>())).await;
    let op = ended(&w, &id).await;
    let lines = lines(&log);
    assert_eq!(op["status"], "succeeded", "{op}\n{lines:?}");
    assert_eq!(op["result"]["file_version"], 0x0100_0007);
    assert_eq!(op["result"]["confirmation"], "device_query");
    // It slept through the first notify and collected the one that followed its first report
    // after 14 s, long before the 60-s renotify.
    assert_eq!(lines[..2], ["asleep: Image Notify missed", "wake report"]);
    assert!(at(&lines, "collected Image Notify") > 1, "{lines:?}");
    assert!(started.elapsed() < Wait::from_secs(45), "{lines:?}");
    assert!(lines.iter().all(|l| !l.starts_with("expired")), "{lines:?}");
    let contact = &op["result"]["device_contact"];
    assert_eq!(contact["notifies_sent"], 2, "{contact}");
    assert!(contact["last_heard_at"].is_string(), "{contact}");
    assert!(contact["notify_sent_at"].is_string(), "{contact}");
    assert_eq!(contact["fast_poll_requested"], false, "{contact}");
}

#[tokio::test]
async fn a_sleepy_device_polls_fast_from_its_check_in_until_the_update_ends() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("sleepy.log");
    let w = sleepy_world(&[
        "--sleepy-ota",
        "check-in",
        "--sleepy-ota-log",
        log.to_str().unwrap(),
    ])
    .await;
    // The device already runs this image: the update ends at its first query.
    let id = start_update(&w, &image(0x0100_0000, &[1; 60])).await;
    let op = ended(&w, &id).await;
    assert_eq!(
        op["error"]["code"],
        "already_current",
        "{op}\n{:?}",
        lines(&log)
    );
    let contact = &op["result"]["device_contact"];
    assert_eq!(contact["fast_poll_requested"], true, "{contact}");
    assert_eq!(contact["fast_poll_seconds"], 30.0, "{contact}");
    assert_eq!(contact["fast_poll_stop_sent"], true, "{contact}");
    // Its next check-in, after the update, starts no fast polling.
    let lines = logged(&log, "check-in response start=0 timeout=0", 30).await;
    let first_wake = at(&lines, "wake check-in");
    let fast = at(&lines, "check-in response start=1 timeout=120");
    let collected = at(&lines, "collected Image Notify");
    let stopped = at(&lines, "fast poll stop polling=true");
    let calm = at(&lines, "check-in response start=0 timeout=0");
    assert_eq!(lines[0], "asleep: Image Notify missed", "{lines:?}");
    assert!(first_wake < fast && first_wake < collected, "{lines:?}");
    assert!(
        fast < stopped && collected < stopped && stopped < calm,
        "{lines:?}"
    );
    assert_eq!(
        lines[stopped + 1..calm],
        ["wake check-in"],
        "the device polled fast until the stop: {lines:?}"
    );
}
