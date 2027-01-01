use super::*;
use sha2::{Digest, Sha256, Sha512};
use std::sync::{Arc, Mutex};

pub(super) type Files = Arc<Mutex<std::collections::BTreeMap<String, Vec<u8>>>>;

/// Serve an index and images from replaceable bytes on a loopback port, like a release host.
pub(super) async fn source() -> (String, Files) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let files: Files = Default::default();
    let served = files.clone();
    tokio::spawn(async move {
        let app = axum::Router::new().route(
            "/{file}",
            axum::routing::get(
                move |axum::extract::Path(file): axum::extract::Path<String>| {
                    let files = served.clone();
                    async move {
                        let body = files.lock().unwrap().get(&file).cloned();
                        body.ok_or(axum::http::StatusCode::NOT_FOUND)
                    }
                },
            ),
        );
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{address}/"), files)
}
pub(super) fn publish(files: &Files, name: &str, bytes: Vec<u8>) {
    files.lock().unwrap().insert(name.into(), bytes);
}
/// An index entry in the format the Zigbee2MQTT index uses, for the emulator's first device.
pub(super) fn entry(version: u32, bytes: &[u8], url: &str) -> Value {
    json!({"fileName":"switch.ota","fileVersion":version,"fileSize":bytes.len(),"url":url,
        "sha512":hex::encode(Sha512::digest(bytes)),"imageType":0x5678,"manufacturerCode":0x1234,
        "releaseNotes":"https://example.org/switch/notes","otaHeaderString":"fixture fw 5"})
}
/// The emulator's first device's image in zigpy's index format, with its SHA3-256.
pub(super) fn zigpy_entry(version: u32, bytes: &[u8], url: &str) -> Value {
    use sha3::Digest as _;
    json!({"binary_url":url,"manufacturer_id":0x1234,"image_type":0x5678,"file_version":version,
        "file_size":bytes.len(),"checksum":format!("sha3-256:{}", hex::encode(sha3::Sha3_256::digest(bytes))),
        "release_notes":"- Fixes","release_url":"https://example.org/switch/notes"})
}
async fn configure(w: &mut World, sources: Vec<String>) {
    configure_ota(w, |ota| ota.index_sources = sources).await;
}
async fn configure_ota(w: &mut World, change: impl FnOnce(&mut zeesm::ota_index::Settings)) {
    let mut config: zeesm::config::Config =
        toml::from_str(&std::fs::read_to_string(&w.config).unwrap()).unwrap();
    change(&mut config.ota);
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
}
async fn check(w: &World, kind: &str, id: &str) -> Value {
    let action = if kind == "network" {
        "network.ota.check"
    } else {
        "device.ota.check"
    };
    let mut body = request(kind, id, action, json!({}));
    body["timeout_ms"] = json!(if kind == "network" { 300_000 } else { 120_000 });
    let response = w.submit(&body).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let id = response.json::<Value>().await.unwrap()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    super::ota_tests::finish(w, &id).await
}
async fn start_install(w: &World, resource: &str, check: &str) -> reqwest::Response {
    let mut body = request(
        "resource",
        resource,
        "device.ota.update",
        json!({"check_id":check}),
    );
    body["expected_revision"] =
        w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
    body["timeout_ms"] = json!(120_000);
    w.submit(&body).await
}
async fn install(w: &World, resource: &str, check: &str) -> Value {
    let response = start_install(w, resource, check).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let id = response.json::<Value>().await.unwrap()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    super::ota_tests::finish(w, &id).await
}

#[tokio::test]
async fn firmware_check_reports_current_and_available_firmware_and_installs_the_checked_image() {
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    let mut w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &["--ota-received", received.to_str().unwrap()],
    )
    .await;
    let (base, files) = source().await;
    let index = format!("{base}index.json");
    configure(&mut w, vec![index.clone()]).await;
    let resource = super::ota_tests::switch_resource(&w).await;
    let payload: Vec<u8> = (0..900u32).map(|i| (i * 13 % 251) as u8).collect();
    let bytes = super::ota_tests::image(0x1234, 0x5678, 0x0100_0005, &payload);
    let url = format!("{base}switch-5.ota");
    publish(&files, "switch-5.ota", bytes.clone());

    // The source lists the running version, read from the device's OTA client attributes.
    let listed = json!([entry(0x0100_0000, &bytes, &url)]);
    publish(&files, "index.json", serde_json::to_vec(&listed).unwrap());
    let op = check(&w, "resource", &resource).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["status"], "up_to_date", "{op}");
    assert_eq!(op["result"]["current"]["file_version"], 0x0100_0000);
    assert_eq!(op["result"]["current"]["manufacturer_code"], 0x1234);
    assert_eq!(op["result"]["current"]["image_type"], 0x5678);
    // The software build the device reported in its interview names the running version.
    assert_eq!(op["result"]["current"]["software_build"], "1.2.3");
    assert_eq!(
        op["result"]["sources"],
        json!([{"url":index,"status":"checked"}])
    );
    assert!(
        op["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "index_lookup")
    );
    assert!(!received.exists(), "a check never offers an image");

    // A newer listed version for this model; an entry for another model is ignored.
    let listed = json!([
        {"fileVersion":0x0200_0000,"fileSize":10,"url":url,"sha512":"ab".repeat(64),
            "imageType":0x5678,"manufacturerCode":0x1234,"modelId":"another model"},
        entry(0x0100_0005, &bytes, &url)
    ]);
    publish(&files, "index.json", serde_json::to_vec(&listed).unwrap());
    let checked = check(&w, "resource", &resource).await;
    let result = &checked["result"];
    assert_eq!(result["status"], "update_available", "{checked}");
    assert_eq!(result["current"]["file_version"], 0x0100_0000);
    assert_eq!(result["image"]["file_version"], 0x0100_0005);
    assert_eq!(result["image"]["size"], bytes.len());
    assert_eq!(result["image"]["url"], url);
    assert_eq!(result["image"]["index_url"], index);
    assert_eq!(
        result["image"]["digest"]["sha512"],
        hex::encode(Sha512::digest(&bytes))
    );
    assert_eq!(
        result["image"]["release_notes_url"],
        "https://example.org/switch/notes"
    );
    assert!(!received.exists(), "nothing is installed without Install");

    // One network check downloads the index once; the second device does not answer.
    let network = check(&w, "network", NETWORK).await;
    let summary = &network["result"];
    assert_eq!(network["status"], "succeeded", "{network}");
    assert_eq!(summary["checked"], 2, "{network}");
    assert_eq!(summary["update_available"], 1, "{network}");
    assert_eq!(summary["updates"][0]["resource_id"], resource);
    assert_eq!(summary["updates"][0]["from"], 0x0100_0000);
    assert_eq!(summary["updates"][0]["to"], 0x0100_0005);
    assert_eq!(summary["updates"][0]["size"], bytes.len());
    assert_eq!(summary["updates"][0]["software_build"], "1.2.3");
    assert_eq!(summary["unknown_reasons"]["device_unreachable"], 1);
    assert_eq!(summary["sources"].as_array().unwrap().len(), 1);

    // Install downloads, verifies and stages the checked image, then transfers it.
    let op = install(&w, &resource, checked["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["file_version"], 0x0100_0005);
    assert_eq!(op["result"]["previous_file_version"], 0x0100_0000);
    assert_eq!(op["result"]["source"]["url"], url);
    assert_eq!(op["result"]["source"]["index_url"], index);
    let evidence = op["evidence"].as_array().unwrap();
    let downloaded = evidence
        .iter()
        .find(|e| e["kind"] == "image_downloaded")
        .expect("download provenance");
    assert_eq!(
        downloaded["digest"]["sha512"],
        hex::encode(Sha512::digest(&bytes))
    );
    assert_eq!(downloaded["sha256"], hex::encode(Sha256::digest(&bytes)));
    assert_eq!(downloaded["index_url"], index);
    assert!(evidence.iter().any(|e| e["kind"] == "image_validated"));
    assert_eq!(std::fs::read(&received).unwrap(), bytes);
    let reinterview = &op["result"]["reinterview"]["operation_id"];
    assert_eq!(
        super::ota_tests::finish(&w, reinterview.as_str().unwrap()).await["status"],
        "succeeded"
    );
    // The confirmed version is now current.
    let after = check(&w, "resource", &resource).await;
    assert_eq!(after["result"]["status"], "up_to_date", "{after}");
    assert_eq!(after["result"]["current"]["file_version"], 0x0100_0005);
    // The re-interview after the update read the device's new software build.
    assert_eq!(after["result"]["current"]["software_build"], "1.0.5");
    // A check that found nothing to install cannot start an install.
    let refused = start_install(&w, &resource, after["operation_id"].as_str().unwrap()).await;
    assert_eq!(refused.status(), 409);
    assert_eq!(refused.json::<Value>().await.unwrap()["code"], "no_update");
}

#[tokio::test]
async fn firmware_checks_refuse_unreachable_missing_oversized_and_mismatched_sources() {
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    let mut w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &["--ota-received", received.to_str().unwrap()],
    )
    .await;
    let resource = super::ota_tests::switch_resource(&w).await;

    // Nothing listens at this loopback port.
    let closed = format!("http://127.0.0.1:{}/index.json", port());
    configure(&mut w, vec![closed.clone()]).await;
    let op = check(&w, "resource", &resource).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["status"], "unknown", "{op}");
    assert_eq!(op["result"]["reason"]["code"], "source_unreachable");
    assert_eq!(op["result"]["sources"][0]["url"], closed);
    assert_eq!(op["result"]["sources"][0]["status"], "failed");

    // An empty list disables checks without reading the device.
    configure(&mut w, vec![]).await;
    let op = check(&w, "resource", &resource).await;
    assert_eq!(op["result"]["status"], "unknown", "{op}");
    assert_eq!(op["result"]["reason"]["code"], "no_source");
    assert_eq!(op["result"]["sources"], json!([]));

    let (base, files) = source().await;
    configure(&mut w, vec![format!("{base}index.json")]).await;
    // An index above 16 MiB is refused before it is parsed.
    let mut oversized = vec![b' '; 17 * 1024 * 1024];
    oversized.extend(b"[]");
    publish(&files, "index.json", oversized);
    let op = check(&w, "resource", &resource).await;
    assert_eq!(op["result"]["reason"]["code"], "source_too_large", "{op}");
    // A listed image above the 32 MiB artifact limit is never offered.
    let bytes = super::ota_tests::image(0x1234, 0x5678, 0x0100_0005, &[4; 300]);
    let url = format!("{base}switch-5.ota");
    publish(&files, "switch-5.ota", bytes.clone());
    let mut huge = entry(0x0100_0005, &bytes, &url);
    huge["fileSize"] = json!(40u64 * 1024 * 1024);
    publish(
        &files,
        "index.json",
        serde_json::to_vec(&json!([huge])).unwrap(),
    );
    let op = check(&w, "resource", &resource).await;
    assert_eq!(op["result"]["reason"]["code"], "image_too_large", "{op}");

    // A published SHA-512 that does not match the download is refused before any transfer.
    let mut mismatched = entry(0x0100_0005, &bytes, &url);
    mismatched["sha512"] = json!(hex::encode(Sha512::digest(b"other firmware")));
    publish(
        &files,
        "index.json",
        serde_json::to_vec(&json!([mismatched])).unwrap(),
    );
    let checked = check(&w, "resource", &resource).await;
    assert_eq!(checked["result"]["status"], "update_available", "{checked}");
    let op = install(&w, &resource, checked["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "image_mismatch", "{op}");
    assert_eq!(op["result"]["source"]["url"], url);
    assert!(
        !op["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "image_downloaded")
    );
    assert!(!received.exists(), "no image bytes were offered");

    // A download larger than its published size is refused; the network is free again.
    let mut short = entry(0x0100_0005, &bytes, &url);
    short["fileSize"] = json!(bytes.len() - 10);
    publish(
        &files,
        "index.json",
        serde_json::to_vec(&json!([short])).unwrap(),
    );
    let checked = check(&w, "resource", &resource).await;
    assert_eq!(checked["result"]["status"], "update_available", "{checked}");
    let op = install(&w, &resource, checked["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "image_too_large", "{op}");
    assert!(!received.exists(), "no image bytes were offered");

    // Installs need a retained check of this device.
    let unknown = start_install(&w, &resource, &Uuid::new_v4().to_string()).await;
    assert_eq!(unknown.status(), 404);
    assert_eq!(
        unknown.json::<Value>().await.unwrap()["code"],
        "check_not_found"
    );
}

/// Submit an operation through the MCP execute tool and wait for its outcome; builds without
/// MCP submit it to the API.
#[cfg(feature = "mcp")]
async fn submitted(w: &World, mut body: Value) -> Value {
    body["timeout_ms"] = json!(120_000);
    let mut mcp = super::mcp_tests::Mcp::start(w, true, "2026-07-28").await;
    let reply = mcp
        .rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"execute","arguments":{"request":body}}}))
        .await;
    let id = reply["result"]["structuredContent"]["operation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"))
        .to_owned();
    super::ota_tests::finish(w, &id).await
}
#[cfg(not(feature = "mcp"))]
async fn submitted(w: &World, mut body: Value) -> Value {
    body["timeout_ms"] = json!(120_000);
    let response = w.submit(&body).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let id = response.json::<Value>().await.unwrap()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    super::ota_tests::finish(w, &id).await
}

#[tokio::test]
async fn a_zigpy_release_channel_names_the_index_whose_sha3_verified_image_installs() {
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    let mut w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &["--ota-received", received.to_str().unwrap()],
    )
    .await;
    let (base, files) = source().await;
    // Any URL may be a release channel in zigpy-ota's format; it names the zigpy v2 index.
    let channel = format!("{base}stable.json");
    configure(&mut w, vec![channel.clone()]).await;
    let resource = super::ota_tests::switch_resource(&w).await;
    let payload: Vec<u8> = (0..700u32).map(|i| (i * 7 % 253) as u8).collect();
    let bytes = super::ota_tests::image(0x1234, 0x5678, 0x0100_0005, &payload);
    let older = super::ota_tests::image(0x1234, 0x5678, 0x0100_0003, &payload);
    let url = format!("{base}switch-5.ota");
    publish(&files, "switch-5.ota", bytes.clone());
    // Oldest first, as zigpy-ota lists them: the newest matching entry is the listing.
    let index = json!({"firmwares":[
        zigpy_entry(0x0100_0003, &older, &format!("{base}switch-3.ota")),
        zigpy_entry(0x0100_0005, &bytes, &url),
    ]});
    publish(
        &files,
        "zigpy_v2_ota.json",
        serde_json::to_vec(&index).unwrap(),
    );
    let named = |schema: &str| {
        serde_json::to_vec(&json!({"schemas":{
            "zigpy_v1":{"version":"1","url":format!("{base}zigpy_v1_ota.json")},
            "zigpy_v2":{"version":"2026.10.1","url":format!("{base}{schema}")}}}))
        .unwrap()
    };
    publish(&files, "stable.json", named("zigpy_v2_ota.json"));
    let checked = check(&w, "resource", &resource).await;
    let result = &checked["result"];
    assert_eq!(result["status"], "update_available", "{checked}");
    assert_eq!(result["image"]["file_version"], 0x0100_0005);
    assert_eq!(result["image"]["size"], bytes.len());
    assert_eq!(result["image"]["url"], url);
    // The configured channel is the image's source.
    assert_eq!(result["image"]["index_url"], channel);
    {
        use sha3::Digest as _;
        assert_eq!(
            result["image"]["digest"]["sha3_256"],
            hex::encode(sha3::Sha3_256::digest(&bytes))
        );
    }
    assert_eq!(
        result["image"]["release_notes_url"],
        "https://example.org/switch/notes"
    );
    assert_eq!(
        result["sources"],
        json!([{"url":channel,"status":"checked"}])
    );
    let op = install(&w, &resource, checked["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["source"]["index_url"], channel);
    assert_eq!(std::fs::read(&received).unwrap(), bytes);
    let reinterview = &op["result"]["reinterview"]["operation_id"];
    super::ota_tests::finish(&w, reinterview.as_str().unwrap()).await;
    // A channel naming an index that is not in zigpy's format cannot be read.
    publish(
        &files,
        "index.json",
        serde_json::to_vec(&json!([entry(0x0100_0009, &bytes, &url)])).unwrap(),
    );
    publish(&files, "stable.json", named("index.json"));
    let op = check(&w, "resource", &resource).await;
    assert_eq!(op["result"]["status"], "unknown", "{op}");
    assert_eq!(op["result"]["reason"]["code"], "source_invalid");
}

#[tokio::test]
async fn a_local_directory_offers_its_newest_image_and_installs_exactly_the_checked_file() {
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    let folder = dir.path().join("firmware");
    std::fs::create_dir(&folder).unwrap();
    let mut w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &["--ota-received", received.to_str().unwrap()],
    )
    .await;
    let path = folder.to_str().unwrap().to_owned();
    configure_ota(&mut w, |ota| {
        ota.index_sources = vec![];
        ota.local_directories = vec![path.clone()];
    })
    .await;
    let resource = super::ota_tests::switch_resource(&w).await;
    let payload: Vec<u8> = (0..500u32).map(|i| (i * 11 % 241) as u8).collect();
    let bytes = super::ota_tests::image(0x1234, 0x5678, 0x0100_0005, &payload);
    std::fs::write(
        folder.join("switch-3.ota"),
        super::ota_tests::image(0x1234, 0x5678, 0x0100_0003, &payload),
    )
    .unwrap();
    std::fs::write(folder.join("switch-5.ota"), &bytes).unwrap();
    std::fs::write(folder.join("switch-5-copy.ota"), &bytes).unwrap();
    std::fs::write(folder.join("readme.txt"), b"Zigbee OTA files go here").unwrap();

    let checked = check(&w, "resource", &resource).await;
    let result = &checked["result"];
    assert_eq!(result["status"], "update_available", "{checked}");
    assert_eq!(result["image"]["file_version"], 0x0100_0005);
    assert_eq!(result["image"]["size"], bytes.len());
    assert_eq!(result["image"]["directory"], path);
    // "switch-5-copy.ota" sorts first and is the image; "switch-5.ota" is its duplicate.
    let image_url = result["image"]["url"].as_str().unwrap().to_owned();
    assert!(
        image_url.starts_with("file:///") && image_url.ends_with("/switch-5-copy.ota"),
        "{image_url}"
    );
    assert_eq!(
        result["image"]["digest"]["sha256"],
        hex::encode(Sha256::digest(&bytes))
    );
    let source = &result["sources"][0];
    assert_eq!(source["directory"], path, "{checked}");
    assert_eq!(source["status"], "checked");
    assert_eq!(source["images"], 2);
    assert_eq!(source["ignored"], json!({"malformed":1,"duplicate":1}));
    assert!(!received.exists(), "a check never offers an image");
    // A network check reads the folder once for every device.
    let network = check(&w, "network", NETWORK).await;
    assert_eq!(network["result"]["update_available"], 1, "{network}");
    assert_eq!(network["result"]["sources"][0]["images"], 2, "{network}");

    // A file changed after the check is refused before any byte is offered.
    let changed = super::ota_tests::image(0x1234, 0x5678, 0x0100_0005, &[1; 500]);
    std::fs::write(folder.join("switch-5-copy.ota"), &changed).unwrap();
    let op = install(&w, &resource, checked["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "image_changed", "{op}");
    assert!(!received.exists(), "no image bytes were offered");

    // Through MCP (the API in builds without it): the same check finds the file as it is now
    // and installs exactly it.
    let again = submitted(
        &w,
        request("resource", &resource, "device.ota.check", json!({})),
    )
    .await;
    assert_eq!(again["result"]["status"], "update_available", "{again}");
    assert_eq!(
        again["result"]["image"]["digest"]["sha256"],
        hex::encode(Sha256::digest(&changed))
    );
    let mut body = request(
        "resource",
        &resource,
        "device.ota.update",
        json!({"check_id":again["operation_id"]}),
    );
    body["expected_revision"] =
        w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
    let op = submitted(&w, body).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["file_version"], 0x0100_0005);
    assert_eq!(op["result"]["source"]["url"], image_url);
    assert_eq!(std::fs::read(&received).unwrap(), changed);
    let reinterview = &op["result"]["reinterview"]["operation_id"];
    super::ota_tests::finish(&w, reinterview.as_str().unwrap()).await;
    // The folder's images are not newer now: up to date, and the older file stays unused.
    let after = check(&w, "resource", &resource).await;
    assert_eq!(after["result"]["status"], "up_to_date", "{after}");

    // A missing folder is a typed refusal, not an empty list.
    std::fs::remove_dir_all(&folder).unwrap();
    let op = check(&w, "resource", &resource).await;
    assert_eq!(op["result"]["status"], "unknown", "{op}");
    assert_eq!(op["result"]["reason"]["code"], "directory_missing");
    assert_eq!(op["result"]["sources"][0]["status"], "failed");
    assert_eq!(op["result"]["sources"][0]["directory"], path);
}

async fn schedule(w: &World, resource: &str, action: &str, arguments: Value) -> reqwest::Response {
    let mut body = request("resource", resource, action, arguments);
    body["expected_revision"] =
        w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
    body["timeout_ms"] = json!(10_000);
    w.submit(&body).await
}
async fn scheduled(w: &World, resource: &str, action: &str, arguments: Value) -> Value {
    let response = schedule(w, resource, action, arguments).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let id = response.json::<Value>().await.unwrap()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    super::ota_tests::finish(w, &id).await
}
fn at(offset: Duration) -> String {
    (Utc::now() + offset).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[tokio::test]
async fn scheduled_updates_wait_for_their_window_survive_restarts_and_install_the_checked_image() {
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    let mut w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &["--ota-received", received.to_str().unwrap()],
    )
    .await;
    let (base, files) = source().await;
    let index = format!("{base}index.json");
    configure(&mut w, vec![index.clone()]).await;
    let resource = super::ota_tests::switch_resource(&w).await;
    let bytes = super::ota_tests::image(0x1234, 0x5678, 0x0100_0005, &[3; 400]);
    let url = format!("{base}switch-5.ota");
    publish(&files, "switch-5.ota", bytes.clone());
    publish(
        &files,
        "index.json",
        serde_json::to_vec(&json!([entry(0x0100_0005, &bytes, &url)])).unwrap(),
    );
    let checked = check(&w, "resource", &resource).await;
    assert_eq!(checked["result"]["status"], "update_available", "{checked}");
    let check_id = checked["operation_id"].as_str().unwrap().to_owned();

    // Windows are checked: too short, in the past, or without a check are refused.
    let short = schedule(
        &w,
        &resource,
        "device.ota.schedule",
        json!({"check_id":check_id,"start":at(Duration::hours(1)),"end":at(Duration::minutes(62))}),
    )
    .await;
    assert_eq!(short.status(), 422);
    let past = schedule(
        &w,
        &resource,
        "device.ota.schedule",
        json!({"check_id":check_id,"start":at(-Duration::hours(2)),"end":at(-Duration::hours(1))}),
    )
    .await;
    assert_eq!(past.status(), 422);
    let unknown = schedule(
        &w,
        &resource,
        "device.ota.schedule",
        json!({"check_id":Uuid::new_v4(),"start":at(Duration::hours(1)),"end":at(Duration::hours(2))}),
    )
    .await;
    assert_eq!(unknown.status(), 404);

    // A window tomorrow is kept across a restart; nothing is offered before it opens.
    let (start, end) = (
        at(Duration::days(1)),
        at(Duration::days(1) + Duration::hours(3)),
    );
    let op = scheduled(
        &w,
        &resource,
        "device.ota.schedule",
        json!({"check_id":check_id,"start":start,"end":end}),
    )
    .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["replaced"], false);
    assert_eq!(op["result"]["schedule"]["start"], start);
    assert!(
        op["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "durable_local_commit")
    );
    w.restart().await;
    let listed = w.get("/api/v1/ota-schedules").await;
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{listed}");
    assert_eq!(items[0]["resource_id"], resource);
    assert_eq!(items[0]["start"], start);
    assert_eq!(items[0]["end"], end);
    assert_eq!(items[0]["from_file_version"], 0x0100_0000);
    assert_eq!(items[0]["image"]["file_version"], 0x0100_0005);
    assert_eq!(items[0]["image"]["size"], bytes.len());
    assert!(items[0].get("principal").is_none());
    assert_eq!(
        w.get(&format!("/api/v1/ota-schedules/{resource}")).await["check_id"],
        check_id
    );
    assert!(!received.exists(), "nothing is offered before the window");

    // Removing it leaves nothing; removing again says so.
    let removed = scheduled(&w, &resource, "device.ota.unschedule", json!({})).await;
    assert_eq!(removed["result"]["removed"], true, "{removed}");
    assert_eq!(w.get("/api/v1/ota-schedules").await["items"], json!([]));
    let again = scheduled(&w, &resource, "device.ota.unschedule", json!({})).await;
    assert_eq!(again["result"]["removed"], false, "{again}");

    // A window that opens now starts the ordinary install, with the window's close as deadline.
    let (start, end) = (at(Duration::zero()), at(Duration::minutes(10)));
    let op = scheduled(
        &w,
        &resource,
        "device.ota.schedule",
        json!({"check_id":check_id,"start":start,"end":end}),
    )
    .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let mut update = Value::Null;
    for _ in 0..600 {
        let ops = w.get("/api/v1/operations?limit=250").await;
        if let Some(op) = ops["items"].as_array().unwrap().iter().find(|o| {
            o["action"] == "device.ota.update"
                && o["evidence"]
                    .as_array()
                    .is_some_and(|e| e.iter().any(|e| e["kind"] == "scheduled_start"))
        }) && !["queued", "running"].contains(&op["status"].as_str().unwrap())
        {
            update = op.clone();
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert_eq!(update["status"], "succeeded", "{update}");
    assert_eq!(update["result"]["scheduled"]["start"], start);
    assert_eq!(update["result"]["scheduled"]["end"], end);
    assert_eq!(update["result"]["file_version"], 0x0100_0005);
    assert_eq!(update["result"]["source"]["url"], url);
    // The update runs until the window closes, not longer.
    let deadline =
        chrono::DateTime::parse_from_rfc3339(update["deadline"].as_str().unwrap()).unwrap();
    let close = chrono::DateTime::parse_from_rfc3339(&end).unwrap();
    assert!(
        (close - deadline).num_seconds().abs() <= 2,
        "{deadline} {close}"
    );
    assert_eq!(std::fs::read(&received).unwrap(), bytes);
    // A started schedule is done.
    assert_eq!(w.get("/api/v1/ota-schedules").await["items"], json!([]));
}
