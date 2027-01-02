//! The shared OTA reply path on a native backend's wire: Image Notify, Query Next Image, Image
//! Block and Upgrade End through the backend's own framing to the emulator's OTA client.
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
async fn update(w: &World, bytes: &[u8]) -> Value {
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
    body["timeout_ms"] = json!(60_000);
    let receipt = w.submit(&body).await;
    w.complete(receipt["operation_id"].as_str().unwrap()).await
}

#[tokio::test]
async fn native_ota_serves_blocks_with_device_sequences_and_confirms_the_version() {
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    let w = World::start_extra(
        false,
        &["--ota-client", "--ota-received", received.to_str().unwrap()],
    )
    .await;
    let bytes = image(0x0100_0007, &(0..150u8).collect::<Vec<_>>());
    let op = update(&w, &bytes).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["file_version"], 0x0100_0007);
    assert_eq!(op["result"]["previous_file_version"], 0x0100_0000);
    assert_eq!(op["result"]["confirmation"], "device_query");
    // The client asked for its blocks under its own sequence numbers and got exactly the image.
    assert_eq!(std::fs::read(&received).unwrap(), bytes);
    let kinds: Vec<_> = op["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_owned())
        .collect();
    assert!(kinds.contains(&"image_notify".to_owned()), "{kinds:?}");
}

#[tokio::test]
async fn native_ota_reports_a_device_that_rejects_the_image() {
    let w = World::start_extra(false, &["--ota-client", "--ota-mode", "reject"]).await;
    let op = update(&w, &image(0x0100_0007, &[1; 60])).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "device_rejected_image");
    assert_eq!(op["result"]["device_status"], 0x96);
}
