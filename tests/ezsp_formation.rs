#![cfg(feature = "radio-ezsp")]
//! Ember network creation against the EZSP emulator's persisted-state model.
use std::process::{Child, Command, Stdio};
use tokio::time::{Duration, Instant};
use zeesm::{
    backends::ezsp_backup::formation::{create_or_verify, erase, inspect},
    config::NetworkConfig,
    formation::{Options, Plan},
};
struct Radio {
    _dir: tempfile::TempDir,
    process: Child,
    config: NetworkConfig,
}
impl Drop for Radio {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
async fn blank_radio(version: u8) -> Radio {
    radio(version, &[]).await
}
async fn radio(version: u8, extra: &[&str]) -> Radio {
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready");
    let process = Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"))
        .args([
            "--listen",
            "127.0.0.1:0",
            "--protocol-version",
            &version.to_string(),
            "--no-network",
        ])
        .args(extra)
        .arg("--ready-file")
        .arg(&ready)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let ready_deadline = Instant::now() + Duration::from_secs(5);
    let address = loop {
        assert!(
            Instant::now() < ready_deadline,
            "fixture readiness timed out"
        );
        if let Ok(a) = std::fs::read_to_string(&ready)
            && a.parse::<std::net::SocketAddr>().is_ok()
        {
            break a;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let config = serde_json::from_value(serde_json::json!({"id":uuid::Uuid::new_v4(),"name":"Creation fixture","backend":"ember","transport":format!("tcp:{address}"),"mode":"attach"})).unwrap();
    Radio {
        _dir: dir,
        process,
        config,
    }
}
fn expires() -> Instant {
    Instant::now() + Duration::from_secs(20)
}
async fn allowed() -> anyhow::Result<()> {
    Ok(())
}

#[tokio::test]
async fn ember_creation_forms_a_pro_network_verifies_it_and_never_reforms() {
    for version in [13, 14, 18] {
        let radio = blank_radio(version).await;
        let before = inspect(&radio.config, expires()).await.unwrap();
        assert!(before.blank, "EZSP {version}");
        assert!(before.firmware.starts_with(&format!("EZSP/{version}/")));
        let plan = Plan::new(&Options {
            channel: 20,
            pan_id: Some(0x4242),
            extended_pan_id: None,
            erase_existing: false,
            replace_network: false,
        })
        .unwrap();
        create_or_verify(&radio.config, &plan, before.ieee, true, expires(), allowed)
            .await
            .unwrap_or_else(|e| panic!("EZSP {version}: {e:#}"));
        // The persisted node now reports a Zigbee PRO coordinator, so a second inspection
        // classifies the radio as occupied and reconciliation only verifies.
        let after = inspect(&radio.config, expires()).await.unwrap();
        assert!(!after.blank);
        assert_eq!(after.ieee, before.ieee);
        create_or_verify(&radio.config, &plan, after.ieee, false, expires(), allowed)
            .await
            .unwrap();
        // A different plan is never applied to an occupied radio.
        let other = Plan::new(&Options {
            channel: 20,
            pan_id: Some(0x4242),
            extended_pan_id: None,
            erase_existing: false,
            replace_network: false,
        })
        .unwrap();
        assert!(
            create_or_verify(&radio.config, &other, after.ieee, false, expires(), allowed)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn ember_creation_stops_when_authority_is_lost_before_writes() {
    let radio = blank_radio(14).await;
    let before = inspect(&radio.config, expires()).await.unwrap();
    let plan = Plan::new(&Options {
        channel: 15,
        pan_id: None,
        extended_pan_id: None,
        erase_existing: false,
        replace_network: false,
    })
    .unwrap();
    let refused = create_or_verify(
        &radio.config,
        &plan,
        before.ieee,
        true,
        expires(),
        || async { anyhow::bail!("creation authority expired") },
    )
    .await;
    assert!(refused.is_err());
    assert!(inspect(&radio.config, expires()).await.unwrap().blank);
}

#[tokio::test]
async fn ember_erase_clears_another_network_before_creation() {
    for version in [13, 14, 18] {
        let radio = blank_radio(version).await;
        let first = inspect(&radio.config, expires()).await.unwrap();
        let old = Plan::new(&Options {
            channel: 11,
            pan_id: Some(0x1111),
            extended_pan_id: None,
            erase_existing: false,
            replace_network: false,
        })
        .unwrap();
        create_or_verify(&radio.config, &old, first.ieee, true, expires(), allowed)
            .await
            .unwrap();
        assert!(!inspect(&radio.config, expires()).await.unwrap().blank);
        erase(&radio.config, expires())
            .await
            .unwrap_or_else(|e| panic!("EZSP {version}: {e:#}"));
        let erased = inspect(&radio.config, expires()).await.unwrap();
        assert!(erased.blank, "EZSP {version}");
        let new = Plan::new(&Options {
            channel: 25,
            pan_id: Some(0x2222),
            extended_pan_id: None,
            erase_existing: false,
            replace_network: false,
        })
        .unwrap();
        create_or_verify(&radio.config, &new, erased.ieee, true, expires(), allowed)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn ember_backup_uses_the_nwk_counter_when_firmware_hides_the_aps_counter() {
    let radio = radio(14, &["--restore-mode", "no-aps-counter"]).await;
    let first = inspect(&radio.config, expires()).await.unwrap();
    let plan = Plan::new(&Options {
        channel: 15,
        pan_id: Some(0x1234),
        extended_pan_id: None,
        erase_existing: false,
        replace_network: false,
    })
    .unwrap();
    create_or_verify(&radio.config, &plan, first.ieee, true, expires(), allowed)
        .await
        .unwrap();
    let identity = zeesm::model::CoordinatorIdentity {
        coordinator_ieee: first.ieee.external(),
        extended_pan_id: plan.extended_pan_id.external(),
        pan_id: plan.pan_id,
    };
    let (backup, firmware, extra) =
        zeesm::backends::ezsp_backup::capture(&radio.config, &identity, expires())
            .await
            .unwrap();
    assert!(firmware.starts_with("EZSP/14/"));
    assert_eq!(extra.aps_frame_counter, backup.network_key.frame_counter);
    // The extra current-security bits EmberZNet 8.0 reports are accepted.
    assert_eq!(extra.security_flags & 0x60, 0x60);
    extra.validate(&backup).unwrap();
}

#[tokio::test]
async fn ember_stopped_capture_starts_networking_briefly_when_firmware_requires_it() {
    let radio = radio(14, &["--restore-mode", "no-aps-counter"]).await;
    let first = inspect(&radio.config, expires()).await.unwrap();
    let plan = Plan::new(&Options {
        channel: 15,
        pan_id: Some(0x1234),
        extended_pan_id: None,
        erase_existing: false,
        replace_network: false,
    })
    .unwrap();
    create_or_verify(&radio.config, &plan, first.ieee, true, expires(), allowed)
        .await
        .unwrap();
    let identity = zeesm::model::CoordinatorIdentity {
        coordinator_ieee: first.ieee.external(),
        extended_pan_id: plan.extended_pan_id.external(),
        pan_id: plan.pan_id,
    };
    let (backup, _, extra) =
        zeesm::backends::ezsp_backup::capture_stopped(&radio.config, &identity, expires(), None)
            .await
            .unwrap_or_else(|e| panic!("{e:#}"));
    assert!(backup.network_key.key.same(&plan.network_key));
    assert_eq!(extra.aps_frame_counter, backup.network_key.frame_counter);
    extra.validate(&backup).unwrap();
    // Networking is stopped again afterwards: inspection still classifies the stored network.
    assert!(!inspect(&radio.config, expires()).await.unwrap().blank);
}
