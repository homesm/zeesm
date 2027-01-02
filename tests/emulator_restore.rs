#![cfg(unix)]
//! Process-level security restore boundary; daemon admission/recovery is a separate requirement.
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::{net::TcpStream, time::Instant};
use uuid::Uuid;
use zeesm::{
    backup_radio::{self, Inspection, SecretBytes},
    config::NetworkConfig,
    coordinator_backup::Backup,
    radio::{Reply, Request, read_frame, write_frame},
};
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn private() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    fs::set_permissions(d.path(), fs::Permissions::from_mode(0o700)).unwrap();
    d
}
fn address() -> SocketAddr {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}
fn config(network: Uuid, address: SocketAddr) -> NetworkConfig {
    serde_json::from_value(json!({"id":network,"name":"Restore fixture","backend":"emulator","transport":format!("tcp:{address}"),"mode":"coordinator"})).unwrap()
}
fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}
async fn start(path: &Path, config: &NetworkConfig, blank: bool) -> Process {
    start_mode(path, config, blank, "normal").await
}
async fn start_mode(path: &Path, config: &NetworkConfig, blank: bool, mode: &str) -> Process {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"));
    command
        .args([
            "--listen",
            config.transport.strip_prefix("tcp:").unwrap(),
            "--network-id",
            &config.id.to_string(),
            "--devices",
            "2",
            "--security-state",
        ])
        .arg(path)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.args(["--backup-mode", mode]);
    if blank {
        command.arg("--blank");
    }
    let mut process = Process(command.spawn().unwrap());
    for _ in 0..150 {
        assert!(process.0.try_wait().unwrap().is_none());
        if backup_radio::inspect(config, deadline()).await.is_ok() {
            return process;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("restore fixture did not become ready")
}
async fn inspection(c: &NetworkConfig) -> Inspection {
    backup_radio::inspect(c, deadline()).await.unwrap()
}
async fn capture(c: &NetworkConfig) -> Backup {
    let inspected = inspection(c).await;
    backup_radio::capture(c, inspected.identity.as_ref().unwrap(), deadline())
        .await
        .unwrap()
        .0
}
async fn connected(c: &NetworkConfig) -> TcpStream {
    TcpStream::connect(c.transport.strip_prefix("tcp:").unwrap())
        .await
        .unwrap()
}
async fn begin(
    c: &NetworkConfig,
    evidence: &Inspection,
    bytes: &[u8],
    digest: Option<String>,
) -> TcpStream {
    let mut s = connected(c).await;
    write_frame(&mut s, &Request::Inspect).await.unwrap();
    assert!(matches!(
        read_frame::<Reply, _>(&mut s).await.unwrap(),
        Reply::RadioState { .. }
    ));
    write_frame(
        &mut s,
        &Request::RestoreBegin {
            network_id: c.id,
            expected_network: evidence.network_id,
            expected_revision: evidence.revision,
            coordinator_ieee: evidence.coordinator_ieee.clone(),
            length: bytes.len(),
            sha256: digest.unwrap_or_else(|| hex::encode(Sha256::digest(bytes))),
        },
    )
    .await
    .unwrap();
    s
}
async fn reserved(s: &mut TcpStream) {
    assert!(matches!(
        read_frame::<Reply, _>(s).await.unwrap(),
        Reply::RestoreStatus {
            offset: 0,
            committed: false
        }
    ));
}
async fn send(s: &mut TcpStream, bytes: &[u8]) {
    for (i, chunk) in bytes.chunks(backup_radio::CHUNK).enumerate() {
        let offset = i * backup_radio::CHUNK;
        write_frame(
            s,
            &Request::RestoreChunk {
                offset,
                bytes: chunk.to_vec(),
            },
        )
        .await
        .unwrap();
        assert!(
            matches!(read_frame::<Reply,_>(s).await.unwrap(),Reply::RestoreStatus{offset:n,committed:false} if n==offset+chunk.len())
        );
    }
}
async fn rejected(s: &mut TcpStream) {
    assert!(
        tokio::time::timeout(Duration::from_secs(2), read_frame::<Reply, _>(s))
            .await
            .unwrap()
            .is_err()
    );
}
fn encoded(backup: &Backup) -> SecretBytes {
    let mut bytes = SecretBytes::default();
    serde_json::to_writer(&mut bytes, backup).unwrap();
    bytes
}
async fn ordinary(c: &NetworkConfig) -> TcpStream {
    let mut s = connected(c).await;
    write_frame(&mut s, &Request::Hello { network_id: c.id })
        .await
        .unwrap();
    assert!(matches!(
        read_frame::<Reply, _>(&mut s).await.unwrap(),
        Reply::Hello { .. }
    ));
    s
}
async fn release() {
    tokio::time::sleep(Duration::from_millis(30)).await;
}
#[tokio::test]
async fn blank_restore_preserves_security_and_device_identities_across_process_kill() {
    let source = private();
    let target = private();
    let id = Uuid::new_v4();
    let c = config(id, address());
    let original = start(&source.path().join("radio.json"), &c, false).await;
    let backup = capture(&c).await;
    drop(original);
    let path = target.path().join("radio.json");
    let blank = start(&path, &c, true).await;
    let observed = inspection(&c).await;
    assert!(observed.network_id.is_none());
    assert!(observed.identity.is_none());
    let mut invalid = connected(&c).await;
    write_frame(&mut invalid, &Request::Hello { network_id: id })
        .await
        .unwrap();
    rejected(&mut invalid).await;
    let restored = backup_radio::restore(&c, &observed, &backup, deadline())
        .await
        .unwrap();
    assert!(backup_radio::restored_matches(&backup, &restored));
    assert!(restored.network_key.frame_counter > backup.network_key.frame_counter);
    for (a, b) in backup.devices.iter().zip(&restored.devices) {
        assert!(b.link_key.as_ref().unwrap().tx_counter > a.link_key.as_ref().unwrap().tx_counter);
    }
    let mut ordinary = ordinary(&c).await;
    let operation = Uuid::new_v4();
    write_frame(
        &mut ordinary,
        &Request::Execute {
            id: operation,
            ieee: None,
            endpoint: None,
            action: "network.permit_join".into(),
            arguments: json!({"seconds":0}),
        },
    )
    .await
    .unwrap();
    assert!(
        matches!(read_frame::<Reply,_>(&mut ordinary).await.unwrap(),Reply::Completed{id,..} if id==operation)
    );
    drop(ordinary);
    let before = capture(&c).await;
    drop(blank);
    let _restarted = start(&path, &c, true).await;
    let after = capture(&c).await;
    assert!(backup_radio::restored_matches(&before, &after));
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
}
#[tokio::test]
async fn stale_inspection_and_active_ordinary_sessions_cannot_overwrite_a_radio() {
    let d = private();
    let c = config(Uuid::new_v4(), address());
    let path = d.path().join("radio.json");
    let process = start(&path, &c, false).await;
    let backup = capture(&c).await;
    let original = inspection(&c).await;
    let bytes = encoded(&backup);
    let before = fs::read(&path).unwrap();
    let session = ordinary(&c).await;
    let mut s = begin(&c, &original, bytes.bytes(), None).await;
    rejected(&mut s).await;
    assert!(fs::read(&path).unwrap() == before);
    drop(session);
    release().await;
    let restored = backup_radio::restore(&c, &original, &backup, deadline())
        .await
        .unwrap();
    assert!(backup_radio::restored_matches(&backup, &restored));
    assert!(
        backup_radio::restore(&c, &original, &backup, deadline())
            .await
            .is_err()
    );
    let latest = inspection(&c).await;
    let mut s = begin(&c, &original, bytes.bytes(), None).await;
    rejected(&mut s).await;
    drop(process);
    let _restarted = start(&path, &c, false).await;
    assert!(
        backup_radio::restore(&c, &latest, &backup, deadline())
            .await
            .is_err()
    );
}
#[tokio::test]
async fn partial_corrupt_and_out_of_order_transfers_leave_radio_unchanged_and_release_ownership() {
    let d = private();
    let c = config(Uuid::new_v4(), address());
    let path = d.path().join("radio.json");
    let _process = start(&path, &c, false).await;
    let backup = capture(&c).await;
    let observed = inspection(&c).await;
    let bytes = encoded(&backup);
    release().await;
    let before = fs::read(&path).unwrap();
    let mut upload = begin(&c, &observed, bytes.bytes(), None).await;
    reserved(&mut upload).await;
    let mut denied = connected(&c).await;
    write_frame(&mut denied, &Request::Hello { network_id: c.id })
        .await
        .unwrap();
    rejected(&mut denied).await;
    let mut second = begin(&c, &observed, bytes.bytes(), None).await;
    rejected(&mut second).await;
    write_frame(
        &mut upload,
        &Request::RestoreChunk {
            offset: 0,
            bytes: bytes.bytes()[..10].to_vec(),
        },
    )
    .await
    .unwrap();
    let _ = read_frame::<Reply, _>(&mut upload).await.unwrap();
    drop(upload);
    release().await;
    assert!(fs::read(&path).unwrap() == before);
    for (offset, page) in [
        (1, vec![1]),
        (0, vec![]),
        (0, vec![1; backup_radio::CHUNK + 1]),
    ] {
        let mut s = begin(&c, &observed, bytes.bytes(), None).await;
        reserved(&mut s).await;
        write_frame(
            &mut s,
            &Request::RestoreChunk {
                offset,
                bytes: page,
            },
        )
        .await
        .unwrap();
        rejected(&mut s).await;
    }
    let mut s = begin(&c, &observed, bytes.bytes(), Some("0".repeat(64))).await;
    reserved(&mut s).await;
    send(&mut s, bytes.bytes()).await;
    write_frame(&mut s, &Request::RestoreCommit).await.unwrap();
    rejected(&mut s).await;
    assert!(fs::read(&path).unwrap() == before);
    let current = inspection(&c).await;
    assert_eq!(current.revision, observed.revision);
    backup_radio::restore(&c, &observed, &backup, deadline())
        .await
        .unwrap();
}
#[tokio::test]
async fn invalid_security_and_device_inventory_cannot_reach_durable_commit() {
    let d = private();
    let c = config(Uuid::new_v4(), address());
    let path = d.path().join("radio.json");
    let _process = start(&path, &c, false).await;
    let backup = capture(&c).await;
    let observed = inspection(&c).await;
    release().await;
    let before = fs::read(&path).unwrap();
    for mode in 0..5 {
        let bytes = encoded(&backup);
        let mut candidate = Backup::read(&mut bytes.bytes()).unwrap();
        match mode {
            0 => candidate.devices.pop().map(|_| ()).unwrap(),
            1 => candidate.network_key.frame_counter = u32::MAX,
            2 => candidate.devices[0].link_key.as_mut().unwrap().tx_counter = u32::MAX,
            3 => candidate.security_level = 0,
            _ => candidate.devices[0].link_key = None,
        };
        assert!(
            backup_radio::restore(&c, &observed, &candidate, deadline())
                .await
                .is_err()
        );
        assert!(fs::read(&path).unwrap() == before);
    }
    let mut candidate = Backup::read(&mut encoded(&backup).bytes()).unwrap();
    candidate.coordinator_ieee.0[7] ^= 1;
    assert!(
        backup_radio::restore(&c, &observed, &candidate, deadline())
            .await
            .is_err()
    );
    assert!(fs::read(&path).unwrap() == before);
}
#[tokio::test]
async fn restore_counter_floors_cover_older_network_and_link_key_snapshots() {
    let d = private();
    let c = config(Uuid::new_v4(), address());
    let _process = start(&d.path().join("radio.json"), &c, false).await;
    let backup = capture(&c).await;
    let observed = inspection(&c).await;
    release().await;
    let first = backup_radio::restore(&c, &observed, &backup, deadline())
        .await
        .unwrap();
    release().await;
    let second = backup_radio::restore(&c, &inspection(&c).await, &backup, deadline())
        .await
        .unwrap();
    assert!(backup_radio::restored_matches(&first, &second));
    assert!(second.network_key.frame_counter > first.network_key.frame_counter);
    for (a, b) in first.devices.iter().zip(&second.devices) {
        assert!(b.link_key.as_ref().unwrap().tx_counter > a.link_key.as_ref().unwrap().tx_counter);
    }
}
#[tokio::test]
async fn expired_transfer_releases_the_radio_without_applying_bytes() {
    let d = private();
    let c = config(Uuid::new_v4(), address());
    let path = d.path().join("radio.json");
    let _process = start(&path, &c, false).await;
    let backup = capture(&c).await;
    let observed = inspection(&c).await;
    release().await;
    let before = fs::read(&path).unwrap();
    let mut s = begin(&c, &observed, encoded(&backup).bytes(), None).await;
    reserved(&mut s).await;
    assert!(
        tokio::time::timeout(Duration::from_secs(32), read_frame::<Reply, _>(&mut s))
            .await
            .unwrap()
            .is_err()
    );
    assert!(fs::read(&path).unwrap() == before);
    let _ordinary = ordinary(&c).await;
}
#[tokio::test]
async fn restored_network_identity_is_durable_when_assignment_changes() {
    let a = private();
    let b = private();
    let source = config(Uuid::new_v4(), address());
    let target = config(Uuid::new_v4(), address());
    let _source = start(&a.path().join("radio.json"), &source, false).await;
    let path = b.path().join("radio.json");
    let radio = start(&path, &target, false).await;
    let backup = capture(&source).await;
    let mut destination = target.clone();
    destination.id = source.id;
    let current = inspection(&target).await;
    backup_radio::restore(&destination, &current, &backup, deadline())
        .await
        .unwrap();
    drop(radio);
    let _restarted = start(&path, &destination, false).await;
    assert!(backup_radio::restored_matches(
        &backup,
        &capture(&destination).await
    ));
}
#[test]
fn readback_verification_rejects_altered_keys_and_backend_extensions() {
    // Existing codec fixtures use randomly generated keys, never static credentials.
    let mut backup = zeesm::coordinator_backup::Backup {
        metadata: zeesm::coordinator_backup::Metadata {
            format: "zigpy/open-coordinator-backup".into(),
            version: 1,
            source: "zeesm-test@1".into(),
            internal: None,
        },
        stack_specific: Default::default(),
        coordinator_ieee: zeesm::coordinator_backup::Hex(1u64.to_be_bytes()),
        pan_id: zeesm::coordinator_backup::Hex(1u16.to_be_bytes()),
        extended_pan_id: zeesm::coordinator_backup::Hex(2u64.to_be_bytes()),
        channel: 15,
        channel_mask: vec![15],
        security_level: 5,
        nwk_update_id: 0,
        network_key: zeesm::coordinator_backup::NetworkKey {
            key: zeesm::coordinator_backup::Key::generate(),
            sequence_number: 0,
            frame_counter: 1,
        },
        devices: vec![],
    };
    let actual = Backup::read(&mut encoded(&backup).bytes()).unwrap();
    assert!(backup_radio::restored_matches(&backup, &actual));
    backup.network_key.frame_counter = 2;
    assert!(!backup_radio::restored_matches(&backup, &actual));
    backup.network_key.frame_counter = 1;
    backup.stack_specific.ezsp = Some(zeesm::coordinator_backup::Ezsp { hashed_tclk: None });
    assert!(!backup_radio::restored_matches(&backup, &actual));
    backup.stack_specific.ezsp = None;
    backup.network_key.key = zeesm::coordinator_backup::Key::generate();
    assert!(!backup_radio::restored_matches(&backup, &actual));
}

#[tokio::test]
async fn restore_never_reports_success_without_independent_security_readback() {
    let source = private();
    let target = private();
    let c = config(Uuid::new_v4(), address());
    let original = start(&source.path().join("radio.json"), &c, false).await;
    let backup = capture(&c).await;
    drop(original);
    let path = target.path().join("radio.json");
    let faulty = start_mode(&path, &c, true, "wrong-identity").await;
    assert!(
        backup_radio::restore(&c, &inspection(&c).await, &backup, deadline())
            .await
            .is_err()
    );
    // Failure after writing is uncertain, not evidence that the radio remained blank.
    assert!(inspection(&c).await.network_id.is_some());
    drop(faulty);
    let _restarted = start(&path, &c, false).await;
    assert!(backup_radio::restored_matches(&backup, &capture(&c).await));
}
