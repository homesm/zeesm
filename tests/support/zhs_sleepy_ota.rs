//! Firmware updates reach a sleepy end device through the host stack, whose own indirect queue
//! keeps a frame for a sleepy child for 7.68 s (fixtures/sleepy_ota.rs in the RCP emulator).
//! The sensor is asleep when the update starts and misses the first Image Notify; it then wakes
//! every 14 s and polls only for 1.5 s after each transmission and while it fast polls. A
//! notify sent only on the 60-s cadence falls between its listening windows at 56 s and 70 s;
//! the host stack's APS retransmissions keep it queued until the sensor's wake at 70 s at the
//! earliest, so an update that starts within 45 s must follow one of the sensor's frames.
use super::*;
use sha2::{Digest, Sha256};

/// A joined sleepy sensor that is the sleepy OTA client; the world and its resource ID.
async fn sleepy_sensor(wake: &str, log: &std::path::Path) -> (World, String) {
    let w = World::start_with(
        "sensor",
        &[
            "--ota-client",
            "--sleepy-ota",
            wake,
            "--sleepy-ota-log",
            log.to_str().unwrap(),
        ],
    )
    .await;
    let op = w
        .execute("network", NETWORK, "network.create", json!({"channel":15}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let started = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.wait_state("ready").await;
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    let id = w.devices(1).await[0]["id"].as_str().unwrap().to_owned();
    (w, id)
}
/// Stage the image and run the update with a 90-s deadline until it ends.
async fn update(w: &World, id: &str, bytes: &[u8]) -> Value {
    let staged = w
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
    assert_eq!(staged.status(), 201);
    let artifact = staged.json::<Value>().await.unwrap()["artifact_id"].clone();
    let mut body = json!({"request_id":Uuid::new_v4(),
        "admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),
        "target":{"kind":"resource","id":id},"action":"device.ota.update",
        "arguments":{"artifact_id":artifact},"timeout_ms":90_000});
    body["expected_revision"] = w.get(&format!("resources/{id}")).await["revision"].clone();
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    let operation = response.json::<Value>().await.unwrap()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let until = std::time::Instant::now() + Duration::from_secs(120);
    while std::time::Instant::now() < until {
        let op = w.get(&format!("operations/{operation}")).await;
        if !matches!(op["status"].as_str(), Some("queued" | "running")) {
            return op;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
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
fn at(lines: &[String], line: &str) -> usize {
    lines
        .iter()
        .position(|l| l == line)
        .unwrap_or_else(|| panic!("{line:?} missing: {lines:?}"))
}

#[tokio::test]
async fn host_stack_update_reaches_a_sleepy_sensor_right_after_its_next_report() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("sleepy.log");
    let (w, id) = sleepy_sensor("report", &log).await;
    let started = std::time::Instant::now();
    let op = update(
        &w,
        &id,
        &ota_image(0x0100_0007, &(0..150u8).collect::<Vec<_>>()),
    )
    .await;
    let lines = lines(&log);
    assert_eq!(op["status"], "succeeded", "{op}\n{lines:?}");
    assert_eq!(op["result"]["file_version"], 0x0100_0007);
    assert_eq!(op["result"]["confirmation"], "device_query");
    // It slept through the first notify and collected the one that followed its first report
    // after 14 s, long before the 60-s renotify.
    assert_eq!(lines[..2], ["asleep: Image Notify missed", "wake report"]);
    assert!(at(&lines, "collected Image Notify") > 1, "{lines:?}");
    assert!(started.elapsed() < Duration::from_secs(45), "{lines:?}");
    let contact = &op["result"]["device_contact"];
    // The host stack also reports the sensor's polls as frames, so one more notify may follow
    // a poll it made just before it fell asleep; that one expires in the stack's queue.
    let sent = contact["notifies_sent"].as_u64().unwrap();
    assert!((2..=3).contains(&sent), "{contact}");
    assert!(contact["last_heard_at"].is_string(), "{contact}");
    assert_eq!(contact["fast_poll_requested"], false, "{contact}");
}

#[tokio::test]
async fn host_stack_asks_a_sleepy_sensor_to_poll_fast_until_the_update_ends() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("sleepy.log");
    let (w, id) = sleepy_sensor("check-in", &log).await;
    // The sensor already runs this image: the update ends at its first query.
    let op = update(&w, &id, &ota_image(0x0100_0000, &[1; 60])).await;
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
    let until = std::time::Instant::now() + Duration::from_secs(30);
    let lines = loop {
        let lines = lines(&log);
        if lines
            .iter()
            .any(|l| l == "check-in response start=0 timeout=0")
        {
            break lines;
        }
        assert!(
            std::time::Instant::now() < until,
            "no later check-in: {lines:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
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
        "the sensor polled fast until the stop: {lines:?}"
    );
}
