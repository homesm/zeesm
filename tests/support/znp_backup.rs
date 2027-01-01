use super::*;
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
struct Input {
    network: Key,
    seed: Key,
    router: Key,
    frame_counter: u32,
    shift: u8,
}
fn private_input(dir: &std::path::Path, input: &Input) -> std::path::PathBuf {
    let path = dir.join("security.json");
    std::fs::write(&path, serde_json::to_vec(input).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    path
}
async fn export(w: &World) -> (Value, Option<Backup>) {
    let identity = zeesm::backup_archive::generate_identity();
    let op = manage(
        w,
        "network.backup.export",
        json!({"recipients":[identity.to_public().to_string()]}),
    )
    .await;
    if op["status"] != "succeeded" {
        return (op, None);
    }
    let artifact = op["result"]["artifact"]["artifact_id"].as_str().unwrap();
    let encrypted = w
        .client
        .get(format!("{}/api/v1/artifacts/{artifact}", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let (_, parts) = zeesm::backup_archive::read(encrypted.as_ref(), &identity, |name, input| {
        if name == "coordinator.json" {
            Ok(Some(Backup::read(input)?))
        } else {
            std::io::copy(input, &mut std::io::sink())?;
            Ok(None)
        }
    })
    .unwrap();
    (op, parts.into_iter().flatten().next())
}
/// Z-Stack's seed-derived key: the seed rotated by the shift, mixed with the device address
/// (least significant byte first) repeated twice.
fn derived(seed: &Key, shift: u8, ieee: u64) -> [u8; 16] {
    let address = ieee.to_le_bytes();
    std::array::from_fn(|i| seed.bytes()[(i + usize::from(shift)) % 16] ^ address[i % 8])
}

#[tokio::test]
async fn native_znp_backup_reads_keys_devices_and_counters_from_nv() {
    for (product, layout) in [("1", "aligned"), ("2", "aligned"), ("2", "packed")] {
        let dir = tempfile::tempdir().unwrap();
        let input = Input {
            network: Key::generate(),
            seed: Key::generate(),
            router: Key::generate(),
            frame_counter: 70_000 + product.parse::<u32>().unwrap(),
            shift: 5,
        };
        let path = private_input(dir.path(), &input);
        let w = World::start_extra(
            false,
            &[
                "--backup-input",
                path.to_str().unwrap(),
                "--product",
                product,
                "--nv-layout",
                layout,
            ],
        )
        .await;
        // Stopping captures the coordinator's state for the recovery checkpoint.
        let stopped = manage(&w, "network.stop", json!({})).await;
        assert_eq!(stopped["status"], "succeeded", "{stopped}");
        assert_eq!(
            stopped["result"]["checkpoint_refresh"], "saved",
            "{product}/{layout}: {stopped}"
        );
        let (op, backup) = export(&w).await;
        assert_eq!(op["status"], "succeeded", "{product}/{layout}: {op}");
        assert_eq!(op["result"]["security_state_complete"], true);
        let backup = backup.unwrap();
        assert_eq!(backup.coordinator_ieee.external(), "0x00124b0000000000");
        assert_eq!(backup.extended_pan_id.external(), "0x00124b0000000000");
        assert_eq!(u16::from_be_bytes(backup.pan_id.0), 6754);
        assert_eq!(
            (backup.channel, backup.channel_mask.as_slice()),
            (15, &[15][..])
        );
        assert_eq!((backup.security_level, backup.nwk_update_id), (5, 0));
        assert!(backup.network_key.key.same(&input.network));
        assert_eq!(backup.network_key.sequence_number, 0);
        // The network's own persisted counter, not the larger generic entry.
        assert_eq!(backup.network_key.frame_counter, input.frame_counter);
        let zstack = backup.stack_specific.zstack.as_ref().unwrap();
        assert!(zstack.tclk_seed.as_ref().unwrap().same(&input.seed));
        // Associated and secured devices only; the binding-only entry is not a device.
        assert_eq!(backup.devices.len(), 2, "{product}/{layout}");
        let child = &backup.devices[0];
        assert_eq!(child.ieee_address.external(), "0x00124b0000000001");
        assert_eq!(child.nwk_address.unwrap().0, [0x12, 0x34]);
        assert!(child.is_child);
        let key = child.link_key.as_ref().unwrap();
        assert_eq!(
            key.key.bytes(),
            &derived(&input.seed, input.shift, 0x00124b0000000001)
        );
        assert_eq!((key.tx_counter, key.rx_counter), (100, 50));
        let router = &backup.devices[1];
        assert_eq!(router.ieee_address.external(), "0x00124b0000000002");
        assert_eq!(router.nwk_address.unwrap().0, [0x56, 0x78]);
        assert!(!router.is_child);
        let key = router.link_key.as_ref().unwrap();
        assert!(key.key.same(&input.router));
        assert_eq!((key.tx_counter, key.rx_counter), (200, 20));
        // The stopped checkpoint can drive Z-Stack recovery.
        let actions = w
            .get(&format!(
                "/api/v1/actions?target_kind=network&target_id={NETWORK}"
            ))
            .await;
        let recover = actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["action"] == "network.recover");
        assert!(
            recover.is_some_and(|a| a["available"] == true),
            "{recover:?}"
        );
    }
}

#[tokio::test]
async fn native_znp_backup_refuses_z_stack_1_2_without_breaking_stop() {
    let dir = tempfile::tempdir().unwrap();
    let input = Input {
        network: Key::generate(),
        seed: Key::generate(),
        router: Key::generate(),
        frame_counter: 1,
        shift: 0,
    };
    let path = private_input(dir.path(), &input);
    // The emulator's NV model is Z-Stack 3; product 0 is what a Z-Stack 1.2 build reports.
    let w = World::start_extra(
        false,
        &["--backup-input", path.to_str().unwrap(), "--product", "0"],
    )
    .await;
    let stopped = manage(&w, "network.stop", json!({})).await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    assert_eq!(stopped["result"]["checkpoint_refresh"], "capture_failed");
    let (op, backup) = export(&w).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert!(backup.is_none());
}
