use super::*;
use age::secrecy::ExposeSecret;
use std::path::Path;

async fn restore(
    w: &World,
    archive: &Path,
    identity: &Path,
    retired: bool,
) -> std::process::Output {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_zeesm"));
    command
        .args(["backup", "restore", "--archive"])
        .arg(archive)
        .arg("--identity-file")
        .arg(identity)
        .arg("--config")
        .arg(&w.config);
    if retired {
        command.arg("--source-retired");
    }
    tokio::time::timeout(Wait::from_secs(60), command.kill_on_drop(true).output())
        .await
        .unwrap()
        .unwrap()
}
pub(super) fn use_data_dir(w: &World, name: &str) -> PathBuf {
    let config = std::fs::read_to_string(&w.config).unwrap();
    let current = config
        .lines()
        .find(|l| l.starts_with("data_dir="))
        .unwrap()
        .to_owned();
    let data = w.dir.path().join(name);
    std::fs::write(
        &w.config,
        config.replace(&current, &format!("data_dir={:?}", data.to_string_lossy())),
    )
    .unwrap();
    data
}

#[cfg(unix)]
#[tokio::test]
async fn archive_restore_rebuilds_a_new_gateway_and_blank_radio_with_original_identities() {
    use std::os::unix::fs::PermissionsExt;
    let mut w = World::start(false).await;
    let (resource, component) = w.component().await;
    let key = zeesm::backup_archive::generate_identity();
    backup_export_tests::stop(&w).await;
    let op = backup_export_tests::run(
        &w,
        &backup_export_tests::control(
            &w,
            "network.backup.export",
            json!({"recipients":[key.to_public().to_string()]}),
        )
        .await,
    )
    .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let response = w
        .client
        .get(format!(
            "{}/api/v1/artifacts/{}",
            w.url,
            op["operation_id"].as_str().unwrap()
        ))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    let archive = w.dir.path().join("gateway.zeesm-backup");
    std::fs::write(&archive, response.bytes().await.unwrap()).unwrap();
    let identity = w.dir.path().join("recovery.key");
    std::fs::write(&identity, key.to_string().expose_secret()).unwrap();
    std::fs::set_permissions(&identity, std::fs::Permissions::from_mode(0o600)).unwrap();
    // The source gateway and its radio are retired; a new gateway starts empty.
    w.daemon.take();
    coordinator_recovery_tests::replace_radio(&mut w, "normal", 0).await;

    let evidence_only = use_data_dir(&w, "gateway-b1");
    let output = restore(&w, &archive, &identity, false).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["coordinator_checkpoint_restorable"], false);
    assert_eq!(report["devices_restored"], 2);
    assert!(evidence_only.join("zeesm.sqlite").exists());

    use_data_dir(&w, "gateway-b2");
    let output = restore(&w, &archive, &identity, true).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["coordinator_checkpoint_restorable"], true);
    // Logical identities are never duplicated into a gateway that already has them.
    let again = restore(&w, &archive, &identity, true).await;
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("already contains network"));

    // Default restore_blank startup rebuilds the blank radio, then attaches.
    w.restart().await;
    assert_eq!(w.component().await, (resource.clone(), component.clone()));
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
    let operations = w.get("/api/v1/operations?limit=250").await;
    assert!(
        operations["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["action"] == "network.recover" && o["status"] == "succeeded"),
        "{operations}"
    );
    // A running daemon owns the data directory.
    let busy = restore(&w, &archive, &identity, true).await;
    assert!(String::from_utf8_lossy(&busy.stderr).contains("stop it first"));
}

#[cfg(unix)]
#[tokio::test]
async fn api_archive_restore_fills_a_stopped_network_and_recovers_a_blank_radio() {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    let mut w = World::start(false).await;
    let (resource, component) = w.component().await;
    let key = zeesm::backup_archive::generate_identity();
    backup_export_tests::stop(&w).await;
    let op = backup_export_tests::run(
        &w,
        &backup_export_tests::control(
            &w,
            "network.backup.export",
            json!({"recipients":[key.to_public().to_string()]}),
        )
        .await,
    )
    .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let archive = w
        .client
        .get(format!(
            "{}/api/v1/artifacts/{}",
            w.url,
            op["operation_id"].as_str().unwrap()
        ))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let identity = w.dir.path().join("restore.key");
    std::fs::write(&identity, key.to_string().expose_secret()).unwrap();
    std::fs::set_permissions(&identity, std::fs::Permissions::from_mode(0o600)).unwrap();
    // Retire the source radio; a new gateway starts with the network stopped and empty.
    w.daemon.take();
    coordinator_recovery_tests::replace_radio(&mut w, "normal", 0).await;
    use_data_dir(&w, "gateway-api");
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        config
            .replace(
                "[backup]\nautomatic_refresh=false\n",
                &format!(
                    "[backup]\nautomatic_refresh=false\nrestore_identity_file={:?}\n",
                    identity.to_string_lossy()
                ),
            )
            .replace("mode=\"attach\"\n", "mode=\"attach\"\nautostart=false\n"),
    )
    .unwrap();
    w.launch().await;
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["state"], "stopped", "{network}");
    assert!(
        w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let uploaded = w
        .client
        .post(format!("{}/api/v1/artifacts", w.url))
        .bearer_auth(&w.token)
        .header("content-type", "application/octet-stream")
        .header("x-zeesm-artifact-kind", "backup_import")
        .header("x-zeesm-artifact-length", archive.len())
        .header(
            "x-zeesm-artifact-sha256",
            hex::encode(Sha256::digest(&archive)),
        )
        .body(archive.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(uploaded.status(), 201, "{}", uploaded.text().await.unwrap());
    let artifact: Value = uploaded.json().await.unwrap();
    // A check reports the destination checks and changes nothing.
    let mut check = request(
        "network",
        NETWORK,
        "backup.restore",
        json!({"artifact_id":artifact["artifact_id"],"check_only":true}),
    );
    check["expected_revision"] = network["revision"].clone();
    check["timeout_ms"] = json!(30000);
    let checked = backup_export_tests::run(&w, &check).await;
    assert_eq!(checked["status"], "succeeded", "{checked}");
    assert_eq!(checked["result"]["applied"], false, "{checked}");
    let preflight = &checked["result"]["preflight"];
    assert_eq!(preflight["network_matches"], true, "{preflight}");
    assert_eq!(preflight["backend_compatible"], true, "{preflight}");
    assert_eq!(preflight["devices"], 2, "{preflight}");
    assert!(preflight["conflict"].is_null(), "{preflight}");
    assert_eq!(preflight["catalog"]["same"], true, "{preflight}");
    assert_eq!(preflight["catalog"]["missing_profiles"], json!([]));
    // Without the retirement statement the checkpoint could not rebuild a radio.
    assert_eq!(preflight["radio_restorable"], false, "{preflight}");
    assert!(
        checked["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["kind"] != "durable_local_commit"),
        "{checked}"
    );
    assert!(
        w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let mut body = request(
        "network",
        NETWORK,
        "backup.restore",
        json!({"artifact_id":artifact["artifact_id"],"source_retired":true}),
    );
    body["expected_revision"] = network["revision"].clone();
    body["timeout_ms"] = json!(30000);
    let op = backup_export_tests::run(&w, &body).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["devices_restored"], 2);
    assert_eq!(op["result"]["coordinator_checkpoint_restorable"], true);
    assert_eq!(w.component().await, (resource.clone(), component.clone()));
    let restored = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert!(restored["coordinator_identity"].is_object(), "{restored}");

    // A second restore into the now-populated network is refused.
    let mut again = request(
        "network",
        NETWORK,
        "backup.restore",
        json!({"artifact_id":artifact["artifact_id"],"source_retired":true}),
    );
    again["expected_revision"] = restored["revision"].clone();
    again["timeout_ms"] = json!(30000);
    let refused = w.submit(&again).await;
    assert_eq!(refused.status(), 409);
    assert_eq!(
        refused.json::<Value>().await.unwrap()["code"],
        "network_in_use"
    );
    // The same network's own archive replaces its records (a radio found blank).
    let mut replace = request(
        "network",
        NETWORK,
        "backup.restore",
        json!({"artifact_id":artifact["artifact_id"],"source_retired":true,"replace_records":true}),
    );
    replace["expected_revision"] = restored["revision"].clone();
    replace["timeout_ms"] = json!(30000);
    let op = backup_export_tests::run(&w, &replace).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["devices_restored"], 2, "{op}");
    assert_eq!(op["result"]["replaced"]["devices"], 2, "{op}");
    assert_eq!(w.component().await, (resource.clone(), component.clone()));

    // Starting the network rebuilds the blank radio from the restored checkpoint.
    let start = backup_export_tests::run(
        &w,
        &backup_export_tests::control(&w, "network.start", json!({})).await,
    )
    .await;
    assert_eq!(start["status"], "succeeded", "{start}");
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
