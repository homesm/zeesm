#![cfg(feature = "radio-ezsp")]
use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
};
use tokio::time::{Duration, Instant};
use zeesm::{
    backends::ezsp_backup::{
        capture,
        restore::{CounterFloor, write},
    },
    backup_native_ember::Native,
    config::NetworkConfig,
    model::CoordinatorIdentity,
};
struct Radio {
    _dir: tempfile::TempDir,
    process: Child,
    config: NetworkConfig,
    audit: PathBuf,
}
impl Drop for Radio {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
impl Radio {
    async fn start(version: u8, blank: bool, mode: &str) -> Self {
        Self::start_with(version, blank, mode, &[]).await
    }
    async fn start_with(version: u8, blank: bool, mode: &str, extra: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let audit = dir.path().join("writes");
        let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"));
        command
            .args([
                "--listen",
                "127.0.0.1:0",
                "--protocol-version",
                &version.to_string(),
                "--restore-mode",
                mode,
            ])
            .arg("--ready-file")
            .arg(&ready)
            .arg("--restore-audit")
            .arg(&audit)
            .args(extra)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        if blank {
            command.arg("--no-network");
        }
        let process = command.spawn().unwrap();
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
        let config=serde_json::from_value(serde_json::json!({"id":uuid::Uuid::new_v4(),"name":"Restore fixture","backend":"ember","transport":format!("tcp:{address}"),"mode":"attach"})).unwrap();
        Self {
            _dir: dir,
            process,
            config,
            audit,
        }
    }
    fn writes(&self) -> Vec<String> {
        std::fs::read_to_string(&self.audit)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}
fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(15)
}
async fn source(version: u8) -> Native {
    let radio = Radio::start(version, false, "normal").await;
    let identity = CoordinatorIdentity {
        coordinator_ieee: "0x00124b0001abcdef".into(),
        extended_pan_id: "0x1122334455667788".into(),
        pan_id: 6754,
    };
    let (coordinator, _, extra) = capture(&radio.config, &identity, deadline()).await.unwrap();
    Native {
        format: "zeesm-ember-security".into(),
        version: 1,
        coordinator,
        extra,
    }
}
fn floor(source: &Native) -> CounterFloor {
    // This isolated fixture emits no RF traffic. A live source needs its own proven freshness procedure.
    CounterFloor {
        network: source.coordinator.network_key.frame_counter + 1,
        aps: source.extra.aps_frame_counter + 1,
    }
}
#[tokio::test]
async fn ember_restore_writes_keys_counters_children_and_survives_independent_reset() {
    for version in [13, 14, 16, 17, 18, 19] {
        let mut source = source(version).await;
        source.coordinator.channel = 20;
        source.coordinator.channel_mask = vec![15, 20];
        source.coordinator.nwk_update_id = 9;
        let radio = Radio::start(version, true, "normal").await;
        let counters = floor(&source);
        let called = AtomicBool::new(false);
        let (actual, extra) = write(
            &radio.config,
            &source,
            counters,
            false,
            deadline(),
            || async {
                called.store(true, Ordering::SeqCst);
                Ok(())
            },
        )
        .await
        .unwrap();
        assert!(called.load(Ordering::SeqCst));
        assert_eq!(actual.identity(), source.coordinator.identity());
        assert_eq!(actual.channel, 20);
        assert_eq!(actual.nwk_update_id, 9);
        assert!(
            actual
                .network_key
                .key
                .same(&source.coordinator.network_key.key)
        );
        assert!(extra.trust_center_key.same(&source.extra.trust_center_key));
        assert!(
            actual.network_key.frame_counter >= counters.network
                && extra.aps_frame_counter >= counters.aps
        );
        let saved = source.coordinator.devices[0].link_key.as_ref().unwrap();
        let restored = actual.devices[0].link_key.as_ref().unwrap();
        assert!(saved.key.same(&restored.key));
        assert!(restored.tx_counter >= counters.aps);
        assert_eq!(restored.rx_counter, 0);
        assert!(actual.devices[0].is_child);
        assert_eq!(extra.children[0].index, source.extra.children[0].index);
        let writes = radio.writes();
        for command in ["0068", "010e", "001e", "00ac", "0103"] {
            assert!(writes.iter().any(|v| v == command));
        }
        assert_eq!(writes.iter().filter(|v| v.as_str() == "0103").count(), 2);
        // Capture reopens ASH, resetting and reinitializing the fixture from its persisted state.
        let (again, _, _) = capture(&radio.config, &actual.identity(), deadline())
            .await
            .unwrap();
        assert!(again.network_key.key.same(&actual.network_key.key));
        assert_eq!(again.nwk_update_id, 9);
        assert_eq!(
            radio.writes(),
            writes,
            "readback must not reapply restore writes"
        );
    }
}
#[tokio::test]
async fn ember_move_onto_emberznet_8_reads_stored_counters_and_keeps_the_channel_mask() {
    // A move from EmberZNet 7 (EZSP 13) onto EmberZNet 8.0, which answers getValue for neither
    // outgoing counter and stores every channel in its network-management token at formation.
    let mut source = source(13).await;
    source.coordinator.channel = 20;
    source.coordinator.channel_mask = vec![20];
    // Well-known key for joiners: what a move from the host stack writes.
    source.extra.extended_security_flags = 0x0010;
    // A move's bound: one value above every counter the source used.
    let highest = source
        .coordinator
        .network_key
        .frame_counter
        .max(source.extra.aps_frame_counter)
        + 1;
    let counters = CounterFloor {
        network: highest,
        aps: highest,
    };
    // Stored counters ahead of the floor refuse the target before anything is written.
    let ahead = Radio::start(14, true, "hidden-ahead-counters").await;
    let called = AtomicBool::new(false);
    let error = write(
        &ahead.config,
        &source,
        counters,
        true,
        deadline(),
        || async {
            called.store(true, Ordering::SeqCst);
            Ok(())
        },
    )
    .await
    .err()
    .expect("stored counters ahead of the floor are refused");
    assert!(
        format!("{error:#}").contains("outgoing counters exceed the restore floor"),
        "{error:#}"
    );
    assert!(!called.load(Ordering::SeqCst));
    assert!(ahead.writes().is_empty());
    let radio = Radio::start(14, true, "no-aps-counter").await;
    let (actual, extra) = write(
        &radio.config,
        &source,
        counters,
        true,
        deadline(),
        || async {
            called.store(true, Ordering::SeqCst);
            Ok(())
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e:#}"));
    assert!(called.load(Ordering::SeqCst));
    assert_eq!(actual.identity(), source.coordinator.identity());
    assert!(
        actual
            .network_key
            .key
            .same(&source.coordinator.network_key.key)
    );
    assert_eq!(
        (actual.channel, actual.channel_mask.clone()),
        (20, vec![20])
    );
    // Resumed after the reset from the block the NWK token holds: above the floor, within a block.
    assert!(
        (highest..highest + 4096).contains(&actual.network_key.frame_counter),
        "{}",
        actual.network_key.frame_counter
    );
    assert!(extra.aps_frame_counter >= highest);
    assert_eq!(extra.extended_security_flags & 0x0010, 0x0010);
    // The link keys' outgoing counter resumed from the APS token's block too.
    let tx = actual.devices[0].link_key.as_ref().unwrap().tx_counter;
    assert!((highest..highest + 4096).contains(&tx), "{tx}");
    assert!(radio.writes().iter().any(|v| v == "0068"));
}
/// The outgoing counters each networking start of the emulated radio used, as its counter log
/// records them: NWK from (inclusive) and to (exclusive), then APS from and to.
fn used(log: &std::path::Path) -> Vec<[u32; 4]> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let values: Vec<u32> = line.split(' ').map(|v| v.parse().unwrap()).collect();
            [values[0], values[1], values[2], values[3]]
        })
        .collect()
}
/// A restore attempt that formed the network and then failed its readback has transmitted:
/// the readback's counters come with the error, and stopping the radio measures limits above
/// every counter the attempt used. A retry written at those limits after the radio was erased
/// uses none of them again; the checkpoint's own floor would (EmberZNet 8.0, whose counters
/// resume from 4,096-frame token blocks after a reset).
#[tokio::test]
async fn a_failed_ember_attempt_is_measured_above_every_counter_it_used() {
    use zeesm::backends::ezsp_backup::{formation, restore::stopped};
    let mut source = source(13).await;
    source.coordinator.channel = 20;
    source.coordinator.channel_mask = vec![20];
    source.extra.extended_security_flags = 0x0010;
    let highest = source
        .coordinator
        .network_key
        .frame_counter
        .max(source.extra.aps_frame_counter)
        + 1;
    let counters = CounterFloor {
        network: highest,
        aps: highest,
    };
    let logs = tempfile::tempdir().unwrap();
    let log = logs.path().join("counters");
    let radio = Radio::start_with(
        14,
        true,
        "no-aps-counter",
        &[
            "--traffic",
            "3000",
            "--readback-faults",
            "1",
            "--counter-log",
            log.to_str().unwrap(),
        ],
    )
    .await;
    let since = Instant::now();
    let error = write(
        &radio.config,
        &source,
        counters,
        true,
        deadline(),
        || async { Ok(()) },
    )
    .await
    .err()
    .expect("the wrong key read back fails the attempt");
    let readback = *error
        .downcast_ref::<zeesm::backup_radio::Readback>()
        .unwrap_or_else(|| panic!("no readback counters: {error:#}"));
    // The formation and the readback's own start each sent traffic.
    let first = used(&log);
    assert_eq!(first.len(), 2, "{first:?}");
    let network_end = first.iter().map(|u| u[1]).max().unwrap();
    let aps_end = first.iter().map(|u| u[3]).max().unwrap();
    assert!(
        counters.network < network_end,
        "the attempt used counters above the checkpoint's floor"
    );
    // The readback read the counter its own start reached, in a later token block.
    assert_eq!(readback.counters.network, first[1][1], "{first:?}");
    assert!(readback.counters.aps >= first[1][3], "{readback:?}");
    let bound = stopped(
        &radio.config,
        readback.counters.higher(counters),
        since,
        deadline(),
    )
    .await
    .unwrap_or_else(|e| panic!("{e:#}"));
    assert_eq!(used(&log).len(), 2, "stopping the radio started no network");
    // The measured rule: above the readings by the queued frames, and above every counter used.
    assert!(
        bound.network > readback.counters.network + 1024
            && bound.aps > readback.counters.aps + 1024,
        "{bound:?} {readback:?}"
    );
    assert!(bound.network > network_end && bound.aps > aps_end);
    // The radio is erased, as a reflash with NVM erase leaves it, and the retry starts there.
    formation::erase(&radio.config, deadline())
        .await
        .unwrap_or_else(|e| panic!("{e:#}"));
    let (actual, _) = write(&radio.config, &source, bound, true, deadline(), || async {
        Ok(())
    })
    .await
    .unwrap_or_else(|e| panic!("{e:#}"));
    let retry = used(&log)[2..].to_vec();
    assert_eq!(retry.len(), 2, "{retry:?}");
    for u in &retry {
        assert!(
            u[0] >= network_end && u[2] >= aps_end,
            "the retry used a counter the failed attempt used: {u:?} after {first:?}"
        );
    }
    assert!(actual.network_key.frame_counter >= bound.network);
}
#[tokio::test]
async fn ember_restore_rejects_incompatible_or_occupied_targets_before_security_writes() {
    let source = source(19).await;
    for (version, blank, mode) in [
        (19, false, "normal"),
        (14, true, "normal"),
        (19, true, "small-table"),
        (19, true, "token-layout"),
        (19, true, "ahead-counters"),
    ] {
        let radio = Radio::start(version, blank, mode).await;
        let called = AtomicBool::new(false);
        assert!(
            write(
                &radio.config,
                &source,
                floor(&source),
                false,
                deadline(),
                || async {
                    called.store(true, Ordering::SeqCst);
                    Ok(())
                }
            )
            .await
            .is_err()
        );
        assert!(!called.load(Ordering::SeqCst));
        assert!(radio.writes().is_empty());
    }
    let radio = Radio::start(19, true, "normal").await;
    assert!(
        write(
            &radio.config,
            &source,
            floor(&source),
            false,
            deadline(),
            || async { anyhow::bail!("authority revoked") }
        )
        .await
        .is_err()
    );
    assert!(radio.writes().is_empty());
    for counters in [
        CounterFloor {
            network: source.coordinator.network_key.frame_counter,
            aps: u32::MAX - 1,
        },
        CounterFloor {
            network: u32::MAX,
            aps: u32::MAX,
        },
        CounterFloor {
            network: 9999,
            aps: source.extra.aps_frame_counter,
        },
    ] {
        assert!(
            write(
                &radio.config,
                &source,
                counters,
                false,
                deadline(),
                || async { Ok(()) }
            )
            .await
            .is_err()
        );
        assert!(radio.writes().is_empty());
    }
}
#[tokio::test]
async fn ember_restore_never_reports_success_for_partial_writes_or_bad_readback() {
    let source = source(19).await;
    for mode in [
        "reject-key",
        "child-token-mismatch",
        "low-counter",
        "wrong-readback-key",
    ] {
        let radio = Radio::start(19, true, mode).await;
        assert!(
            write(
                &radio.config,
                &source,
                floor(&source),
                false,
                deadline(),
                || async { Ok(()) }
            )
            .await
            .is_err(),
            "fault {mode}"
        );
        assert!(radio.writes().iter().any(|v| v == "0068"));
    }
}
