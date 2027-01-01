use super::*;
use zeesm::backup_native_ember::Native;
use zeesm::coordinator_backup::{Backup, Key};
async fn manage(w: &World, action: &str, arguments: Value) -> Value {
    let mut r = request("network", NETWORK, action, arguments);
    r["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    r["timeout_ms"] = json!(120000);
    let admitted = w.submit(&r).await;
    w.complete(admitted["operation_id"].as_str().unwrap()).await
}
#[derive(serde::Serialize)]
struct Keys {
    network: Key,
    root: Key,
    alternate: Key,
    device: Key,
}
enum Member {
    Portable(Backup),
    Native(Box<Native>),
    Other,
}
#[tokio::test]
async fn native_ezsp_backup_preserves_keys_children_and_counters_for_every_supported_version() {
    for version in [13, 14, 16, 17, 18, 19] {
        let source = tempfile::tempdir().unwrap();
        let keyfile = source.path().join("security.json");
        let keys = Keys {
            network: Key::generate(),
            root: Key::generate(),
            alternate: Key::generate(),
            device: Key::generate(),
        };
        std::fs::write(&keyfile, serde_json::to_vec(&keys).unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&keyfile, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let mut w = World::start_backend(
            false,
            &[
                "--protocol-version",
                &version.to_string(),
                "--backup-mode",
                "alternate",
                "--security-input",
                keyfile.to_str().unwrap(),
            ],
            if version == 19 { "ember" } else { "ezsp" },
        )
        .await;
        let devices = w.get("/api/v1/resources").await;
        assert_eq!(
            manage(&w, "network.stop", json!({})).await["status"],
            "succeeded"
        );
        let identity = zeesm::backup_archive::generate_identity();
        let mut request = request(
            "network",
            NETWORK,
            "network.backup.export",
            json!({"recipients":[identity.to_public().to_string()]}),
        );
        request["timeout_ms"] = json!(120000);
        request["expected_revision"] =
            w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
        let receipt = w.submit(&request).await;
        let op = w.complete(receipt["operation_id"].as_str().unwrap()).await;
        assert_eq!(op["status"], "succeeded", "{op}");
        assert_eq!(op["result"]["recovery_checkpoint_retained"], true);
        let artifact = op["result"]["artifact"]["artifact_id"].as_str().unwrap();
        let response = w
            .client
            .get(format!("{}/api/v1/artifacts/{artifact}", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let encrypted = response.bytes().await.unwrap();
        let (manifest, parts) =
            zeesm::backup_archive::read(encrypted.as_ref(), &identity, |name, input| match name {
                "coordinator.json" => Ok(Member::Portable(Backup::read(input)?)),
                "coordinator.native" => Ok(Member::Native(Box::new(Native::read(input)?))),
                _ => {
                    std::io::copy(input, &mut std::io::sink())?;
                    Ok(Member::Other)
                }
            })
            .unwrap();
        assert!(manifest.security_state_complete);
        let bundle = zeesm::backup_bundle::read(encrypted.as_ref(), &identity).unwrap();
        assert!(bundle.native_ember().is_some());
        assert_eq!(bundle.report()["restore_authorized"], false);
        assert_eq!(bundle.manifest().network_id.to_string(), NETWORK);
        let portable = parts
            .iter()
            .find_map(|v| {
                if let Member::Portable(p) = v {
                    Some(p)
                } else {
                    None
                }
            })
            .unwrap();
        let native = parts
            .iter()
            .find_map(|v| {
                if let Member::Native(p) = v {
                    Some(p)
                } else {
                    None
                }
            })
            .unwrap();
        native.validate().unwrap();
        assert!(portable.network_key.key.same(&keys.network));
        assert!(native.coordinator.network_key.key.same(&keys.network));
        assert!(native.extra.trust_center_key.same(&keys.root));
        assert!(
            portable
                .stack_specific
                .ezsp
                .as_ref()
                .unwrap()
                .hashed_tclk
                .as_ref()
                .unwrap()
                .same(&keys.root)
        );
        assert!(
            native
                .extra
                .alternate_network_key
                .as_ref()
                .unwrap()
                .key
                .same(&keys.alternate)
        );
        assert_eq!(
            native
                .extra
                .alternate_network_key
                .as_ref()
                .unwrap()
                .sequence,
            8
        );
        assert_eq!(portable.network_key.sequence_number, 7);
        assert!(portable.network_key.frame_counter >= 1003);
        assert!(native.extra.aps_frame_counter >= 2003);
        assert_eq!(native.extra.protocol, version);
        assert_eq!(native.extra.link_metadata.len(), 1);
        assert_eq!(native.extra.link_metadata[0].index, 1);
        assert_eq!(portable.devices.len(), 1);
        assert!(portable.devices[0].is_child);
        assert!(
            portable.devices[0]
                .link_key
                .as_ref()
                .unwrap()
                .key
                .same(&keys.device)
        );
        assert!(portable.devices[0].link_key.as_ref().unwrap().rx_counter >= 303);
        assert!(portable.devices[0].link_key.as_ref().unwrap().tx_counter >= 503);
        assert_eq!(native.extra.children[0].remaining_timeout, 300);
        let db = rusqlite::Connection::open(w._dir.path().join("data/zeesm.sqlite")).unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM coordinator_checkpoints", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
        let stored: Vec<u8> = db
            .query_row(
                "SELECT body FROM coordinator_checkpoints WHERE slot=0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let saved = Native::read(&mut stored.as_slice()).unwrap();
        assert!(saved.coordinator.network_key.key.same(&keys.network));
        assert_eq!(
            saved.extra.aps_frame_counter,
            native.extra.aps_frame_counter
        );
        assert_eq!(
            saved.coordinator.network_key.frame_counter,
            portable.network_key.frame_counter
        );
        // Stop measured an outgoing-counter bound; the export reset carries it forward.
        assert!(db.query_row("SELECT json_extract(metadata,'$.restorable') FROM coordinator_checkpoints WHERE slot=0", [], |r| r.get::<_, bool>(0)).unwrap());
        let bound = saved.extra.counter_bound.expect("carried counter bound");
        assert!(bound.network > saved.coordinator.network_key.frame_counter);
        let actions = w
            .get(&format!(
                "/api/v1/actions?target_kind=network&target_id={NETWORK}"
            ))
            .await;
        assert!(!actions.to_string().contains("security_restore_unavailable"));
        w.restart().await;
        assert_eq!(db.query_row("SELECT count(*) FROM coordinator_checkpoints WHERE json_extract(metadata,'$.restorable')=1", [], |r| r.get::<_,i64>(0)).unwrap(), 0);
        assert_eq!(
            w.get("/api/v1/resources").await["items"][0]["id"],
            devices["items"][0]["id"]
        );
        assert_eq!(
            w.submit(&request).await["operation_id"],
            receipt["operation_id"]
        );
    }
}
#[tokio::test]
async fn native_ezsp_backup_rejects_incomplete_or_changing_security_without_artifact_or_checkpoint()
{
    for mode in [
        "changed-key",
        "truncated-key",
        "key-denied",
        "missing-counter",
        "duplicate-key",
        "wrong-trust-center",
        "green-power",
        "oversized",
        "counter-regression",
        "aps-counter-regression",
        "changed-child",
        "stopped-counter-regression",
        "stopped-token-layout",
        "stopped-identity-changed",
    ] {
        let w = World::start_extra(false, &["--backup-mode", mode]).await;
        assert_eq!(
            manage(&w, "network.stop", json!({})).await["status"],
            "succeeded"
        );
        let identity = zeesm::backup_archive::generate_identity();
        let op = manage(
            &w,
            "network.backup.export",
            json!({"recipients":[identity.to_public().to_string()]}),
        )
        .await;
        assert_eq!(op["status"], "failed", "mode {mode}: {op}");
        assert_eq!(op["error"]["code"], "backup_export_failed");
        assert_eq!(
            w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
            "stopped"
        );
        let db = rusqlite::Connection::open(w._dir.path().join("data/zeesm.sqlite")).unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM coordinator_checkpoints", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM artifacts WHERE ready=1", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn ember_snapshots_count_the_key_table_and_the_network_shows_it() {
    let w = World::start_backend(
        false,
        &[
            "--protocol-version",
            "19",
            "--backup-mode",
            "key-table-nearly-full",
        ],
        "ember",
    )
    .await;
    // A live snapshot counts the entries it already reads: 9 device keys in 16 entries.
    let op = manage(&w, "network.backup", json!({})).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(
        op["result"]["key_table"],
        json!({"used":9,"size":16}),
        "{op}"
    );
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(
        network["key_table"],
        json!({"used":9,"size":16,"captured_at":op["result"]["captured_at"]}),
        "{network}"
    );
}

#[tokio::test]
async fn ember_snapshots_record_security_counters_and_the_session_its_trust_center_policy() {
    let w = World::start_backend(false, &["--protocol-version", "19"], "ember").await;
    // The attached session reports the trust-center policy attach set.
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(
        network["capabilities"]["trust_center"],
        json!({"install_codes_required":false,"trust_center_rejoins":"always"}),
        "{network}"
    );
    assert_eq!(network["security"], Value::Null, "{network}");
    let op = manage(&w, "network.backup", json!({})).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    let security = &network["security"];
    // The fixture reports key sequence 7 and counters from 1000 (NWK) and 2000 (APS), one
    // more for each read; its key table holds one device key; its security state has the
    // hashed trust-center link key flags.
    assert_eq!(
        security["captured_at"], op["result"]["captured_at"],
        "{security}"
    );
    assert_eq!(security["network_key_sequence"], 7, "{security}");
    let nwk = security["nwk_frame_counter"].as_u64().unwrap();
    let aps = security["aps_frame_counter"].as_u64().unwrap();
    assert!((1001..1100).contains(&nwk), "{security}");
    assert!((2001..2100).contains(&aps), "{security}");
    assert_eq!(security["hashed_trust_center_link_key"], true, "{security}");
    assert_eq!(security["device_link_keys"], 1, "{security}");
    // No key material in the network record.
    let text = network.to_string();
    assert!(!text.contains("\"key\""), "{text}");
}

#[tokio::test]
async fn native_ezsp_backup_preserves_durable_state_without_scanning_temporary_join_keys() {
    for (version, mode) in [
        (13, "transient"),
        (19, "transient-last"),
        (19, "receive-counter-reset"),
        (19, "zigbee4-keys"),
        (19, "authentication-token"),
    ] {
        let w = World::start_backend(
            false,
            &[
                "--protocol-version",
                &version.to_string(),
                "--backup-mode",
                mode,
            ],
            "ember",
        )
        .await;
        assert_eq!(
            manage(&w, "network.stop", json!({})).await["status"],
            "succeeded"
        );
        let key = zeesm::backup_archive::generate_identity();
        let op = manage(
            &w,
            "network.backup.export",
            json!({"recipients":[key.to_public().to_string()]}),
        )
        .await;
        assert_eq!(op["status"], "succeeded", "{op}");
        let artifact = op["result"]["artifact"]["artifact_id"].as_str().unwrap();
        let response = w
            .client
            .get(format!("{}/api/v1/artifacts/{artifact}", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let encrypted = response.bytes().await.unwrap();
        let bundle = zeesm::backup_bundle::read(encrypted.as_ref(), &key).unwrap();
        // Left-out authentication tokens make the capture incomplete.
        let token = mode == "authentication-token";
        assert_eq!(bundle.manifest().security_state_complete, !token, "{mode}");
        assert_eq!(op["result"]["security_state_complete"], !token, "{mode}");
        assert!(
            bundle
                .manifest()
                .exclusions
                .iter()
                .any(|e| e == "temporary_join_authorizations")
        );
        let extra = bundle.native_ember().unwrap();
        assert_eq!(extra.link_metadata.len(), 1);
        // A key from dynamic link key negotiation keeps its Zigbee 4.0 metadata.
        assert_eq!(
            extra.link_metadata[0].flags & 0x0c00,
            if mode == "zigbee4-keys" { 0x0c00 } else { 0 }
        );
        // An authentication token is left out and its device recorded, and the archive
        // says so; restores then name the device as incomplete.
        assert_eq!(
            extra.authentication_tokens.len(),
            usize::from(token),
            "{mode}"
        );
        assert_eq!(
            bundle
                .manifest()
                .exclusions
                .iter()
                .any(|e| e == "zigbee4_authentication_tokens"),
            token
        );
        assert_eq!(
            extra.incomplete().len(),
            usize::from(matches!(mode, "zigbee4-keys" | "authentication-token"))
        );
        assert_eq!(extra.children.len(), 1);
        assert_eq!(bundle.coordinator().devices.len(), 1);
        assert!(bundle.coordinator().devices[0].link_key.is_some());
        assert!(bundle.coordinator().network_key.frame_counter > 0);
        assert!(extra.aps_frame_counter > 0);
    }
}
