use super::*;

/// The widely published install-code example with its CRC, and the same code with a wrong
/// CRC.
const CODE: &str = "83FED3407A939723A5C639B26916D505C3B5";
const WRONG_CRC: &str = "83FED3407A939723A5C639B26916D505C3B4";
const DEVICE: &str = "0x00124b00aabbccdd";

/// Install-code keys the emulated coordinator received, by device IEEE address.
async fn received(w: &World) -> Value {
    let scan = execute(w, "network", NETWORK, "diagnostics.scan", json!({})).await;
    assert_eq!(scan["status"], "succeeded", "{scan}");
    scan["result"]["pairing"]["install_codes"].clone()
}
/// The emulator's fingerprint of a code: the first eight hexadecimal digits of its SHA-256.
fn fingerprint(code: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(&Sha256::digest(hex::decode(code).unwrap())[..4])
}
fn pair(arguments: Value) -> Value {
    request("network", NETWORK, "network.permit_join", arguments)
}
/// Submit a pairing request that admission must refuse; returns the status and the error.
async fn refused(w: &World, arguments: Value) -> (u16, Value) {
    let response = w.submit(&pair(arguments)).await;
    let status = response.status().as_u16();
    (status, response.json().await.unwrap())
}
/// Whether any file below `dir` contains `needle`.
fn stored(dir: &std::path::Path, needle: &[u8]) -> bool {
    std::fs::read_dir(dir).unwrap().flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            return stored(&path, needle);
        }
        std::fs::read(&path).is_ok_and(|bytes| bytes.windows(needle.len()).any(|w| w == needle))
    })
}

#[tokio::test]
async fn pairing_with_an_install_code_gives_the_coordinator_that_device_key_only() {
    let mut w = World::start(false).await;
    let log = w.dir.path().join("daemon.log");
    w.log = Some(log.clone());
    w.restart().await;
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    let support = json!({"short_codes":true,"link_keys":true});
    assert_eq!(network["capabilities"]["install_codes"], support);

    // The text under a Zigbee 3.0 QR code names the device; the window opens as usual.
    let label = format!("Z:00124B00AABBCCDD$I:{CODE}");
    let arguments = json!({"seconds":60,"install_code":{"code":label}});
    let body = pair(arguments.clone());
    let response = w.submit_settled(&body).await;
    assert_eq!(response.status(), 202);
    let receipt: Value = response.json().await.unwrap();
    let open = w.complete(receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(open["status"], "succeeded", "{open}");
    assert_eq!(open["result"]["scope"], "network");
    assert_eq!(open["result"]["install_code"], json!({"ieee":DEVICE}));
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert!(network["permit_join_until"].is_string());
    assert_eq!(network["permit_join_scope"], "network");
    let record = json!({"kind":"code","bytes":18,"fingerprint":fingerprint(CODE)});
    assert_eq!(received(&w).await, json!({DEVICE:record}));

    // The same request ID with the same code returns the same operation; with another code
    // it is a conflict.
    let retried = pair(arguments.clone());
    let first: Value = w.submit(&retried).await.json().await.unwrap();
    let again: Value = w.submit(&retried).await.json().await.unwrap();
    assert_eq!(again["operation_id"], first["operation_id"], "{first}");
    let done = w.complete(first["operation_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    let mut changed = retried.clone();
    changed["arguments"]["install_code"]["code"] = json!(format!("{label}0000"));
    let conflict = w.submit(&changed).await;
    assert_eq!(conflict.status(), 409);

    // A printed code with the IEEE address entered separately, grouped as on a label.
    let printed = "83FE D340 7A93 9723 A5C6 39B2 6916 D505 C3B5";
    let code = json!({"code":printed,"ieee":"00:12:4b:00:11:22:33:44"});
    let second = execute(
        &w,
        "network",
        NETWORK,
        "network.permit_join",
        json!({"seconds":60,"install_code":code}),
    )
    .await;
    assert_eq!(second["status"], "succeeded", "{second}");
    assert_eq!(received(&w).await["0x00124b0011223344"], record);

    // Refusals happen before any radio traffic and never repeat the code.
    let before = received(&w).await;
    let short = &CODE[4..];
    for (arguments, expected) in [
        (
            json!({"seconds":60,"install_code":{"code":WRONG_CRC,"ieee":DEVICE}}),
            "check characters",
        ),
        (
            json!({"seconds":60,"install_code":{"code":CODE}}),
            "IEEE address",
        ),
        (
            json!({"seconds":60,"install_code":{"code":short,"ieee":DEVICE}}),
            "wrong length",
        ),
        (
            json!({"seconds":60,"install_code":{"code":label,"ieee":"0x00124b00aabbccde"}}),
            "doesn't match",
        ),
        (
            json!({"seconds":0,"install_code":{"code":label}}),
            "no install code",
        ),
    ] {
        let (status, error) = refused(&w, arguments).await;
        assert_eq!(status, 422, "{error}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(expected), "{message}");
        assert!(!error.to_string().to_uppercase().contains("83FED340"));
    }
    assert_eq!(received(&w).await, before);

    // Neither the operation records, the database nor the log keep the code.
    let close = execute(
        &w,
        "network",
        NETWORK,
        "network.permit_join",
        json!({"seconds":0}),
    )
    .await;
    assert_eq!(close["status"], "succeeded", "{close}");
    let operations = w.get("/api/v1/operations").await.to_string();
    assert!(!operations.to_uppercase().contains("83FED340"));
    let data = w.dir.path().join("data");
    for needle in [CODE.to_owned(), CODE.to_lowercase(), printed.to_owned()] {
        assert!(!stored(&data, needle.as_bytes()), "{needle}");
    }
    // Neither do the recent lines the logs API serves.
    let served = w
        .client
        .get(format!("{}/api/v1/logs?format=text", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(served.status(), 200);
    let served = served.text().await.unwrap().to_uppercase();
    assert!(served.contains("ZEESM API READY"), "{served}");
    assert!(!served.contains("83FED340") && !served.contains("83FE D340"));
    w.daemon.take();
    let log = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .to_uppercase();
    assert!(!log.contains("83FED340") && !log.contains("83FE D340"));
}

#[tokio::test]
async fn install_codes_are_refused_by_an_adapter_without_support() {
    let w = World::start_extra(false, 0, 2, 0, false, &["--no-install-codes"]).await;
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert!(network["capabilities"]["install_codes"].is_null());
    let label = format!("Z:00124B00AABBCCDD$I:{CODE}");
    let arguments = json!({"seconds":60,"install_code":{"code":label}});
    let (status, error) = refused(&w, arguments).await;
    assert_eq!(status, 422, "{error}");
    assert_eq!(error["code"], "unsupported_action");
    assert_eq!(
        error["message"],
        "This adapter can't pair with install codes."
    );
    // Ordinary pairing still opens.
    let open = execute(
        &w,
        "network",
        NETWORK,
        "network.permit_join",
        json!({"seconds":60}),
    )
    .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    assert_eq!(received(&w).await, json!({}));
}
