#![cfg(unix)]
#[path = "../src/bin/fixtures/security.rs"]
mod security;
use serde_json::json;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};
use uuid::Uuid;
use zeesm::{
    backup_radio::SecretBytes,
    coordinator_backup::{Backup, Hex, Key, Metadata, NetworkKey},
    radio::{Reply, Request, read_frame, write_frame},
};
fn initial(network: Uuid) -> Backup {
    Backup {
        metadata: Metadata {
            format: "zigpy/open-coordinator-backup".into(),
            version: 1,
            source: "zeesm-emulator@1".into(),
            internal: None,
        },
        stack_specific: Default::default(),
        coordinator_ieee: Hex(0x00124b0000000000u64.to_be_bytes()),
        pan_id: Hex(6754u16.to_be_bytes()),
        extended_pan_id: Hex((network.as_u128() as u64).to_be_bytes()),
        channel: 15,
        channel_mask: vec![15],
        security_level: 5,
        nwk_update_id: 0,
        network_key: NetworkKey {
            key: Key::generate(),
            sequence_number: 0,
            frame_counter: 0,
        },
        devices: vec![],
    }
}
fn private() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    root
}
fn snapshot(state: &mut security::Security) -> Backup {
    Backup::read(&mut state.snapshot().unwrap().bytes()).unwrap()
}
#[test]
fn emulator_security_retains_keys_and_reserves_before_counter_use() {
    let root = private();
    let path = root.path().join("radio.json");
    let network = Uuid::new_v4();
    let mut first = security::Security::open(Some(&path), network, initial(network)).unwrap();
    let saved = snapshot(&mut first);
    assert_eq!(first.value.network_key.frame_counter, 0);
    first.next_counter().unwrap();
    assert_eq!(first.value.network_key.frame_counter, 1);
    assert_eq!(snapshot(&mut first).network_key.frame_counter, 256);
    let disk = fs::read(&path).unwrap();
    for _ in 0..255 {
        first.next_counter().unwrap();
    }
    assert!(
        disk == fs::read(&path).unwrap(),
        "reserved counters must not rewrite the fixture on each command"
    );
    drop(first);
    let mut restarted = security::Security::open(Some(&path), network, initial(network)).unwrap();
    assert!(restarted.value.network_key.key.same(&saved.network_key.key));
    assert_eq!(restarted.value.network_key.frame_counter, 256);
    restarted.next_counter().unwrap();
    assert_eq!(restarted.value.network_key.frame_counter, 257);
    assert_eq!(snapshot(&mut restarted).network_key.frame_counter, 512);
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
}
#[test]
fn emulator_security_rejects_concurrent_owners_corruption_and_identity_changes() {
    let root = private();
    let path = root.path().join("radio.json");
    let network = Uuid::new_v4();
    let first = security::Security::open(Some(&path), network, initial(network)).unwrap();
    assert!(security::Security::open(Some(&path), network, initial(network)).is_err());
    drop(first);
    let other = Uuid::new_v4();
    assert!(security::Security::open(Some(&path), other, initial(other)).is_err());
    let mut incompatible = initial(network);
    incompatible.channel = 20;
    incompatible.channel_mask = vec![20];
    assert!(security::Security::open(Some(&path), network, incompatible).is_err());
    fs::write(&path, b"invalid-secret-sentinel").unwrap();
    let error = security::Security::open(Some(&path), network, initial(network))
        .err()
        .unwrap()
        .to_string();
    assert!(!error.contains("sentinel"));
    assert_eq!(fs::read(&path).unwrap(), b"invalid-secret-sentinel");
}
#[test]
fn emulator_security_refuses_public_files_symlinks_and_fifo_inputs() {
    use std::os::unix::fs::symlink;
    let root = private();
    let path = root.path().join("radio.json");
    let network = Uuid::new_v4();
    drop(security::Security::open(Some(&path), network, initial(network)).unwrap());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(security::Security::open(Some(&path), network, initial(network)).is_err());
    fs::remove_file(&path).unwrap();
    symlink(root.path().join("missing"), &path).unwrap();
    assert!(security::Security::open(Some(&path), network, initial(network)).is_err());
    fs::remove_file(&path).unwrap();
    let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert!(security::Security::open(Some(&path), network, initial(network)).is_err());
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(security::Security::open(Some(&path), network, initial(network)).is_err());
}
#[test]
fn emulator_security_persistence_failure_prevents_further_commands_and_exports() {
    let root = private();
    let path = root.path().join("radio.json");
    let network = Uuid::new_v4();
    let mut state = security::Security::open(Some(&path), network, initial(network)).unwrap();
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(state.next_counter().is_err());
    assert_eq!(state.value.network_key.frame_counter, 0);
    fs::remove_dir(&path).unwrap();
    assert!(state.next_counter().is_err());
    assert!(state.snapshot().is_err());
    assert!(!path.exists());
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}
#[test]
fn emulator_security_reclaims_only_a_private_abandoned_pending_file() {
    let root = private();
    let path = root.path().join("radio.json");
    let pending = root.path().join("radio.json.pending");
    let network = Uuid::new_v4();
    drop(security::Security::open(Some(&path), network, initial(network)).unwrap());
    let original = fs::read(&path).unwrap();
    fs::write(&pending, b"partial").unwrap();
    fs::set_permissions(&pending, fs::Permissions::from_mode(0o600)).unwrap();
    drop(security::Security::open(Some(&path), network, initial(network)).unwrap());
    assert!(!pending.exists());
    assert!(original == fs::read(&path).unwrap());
    std::os::unix::fs::symlink(&path, &pending).unwrap();
    assert!(security::Security::open(Some(&path), network, initial(network)).is_err());
    assert!(original == fs::read(&path).unwrap());
}
#[test]
fn emulator_security_exhaustion_never_wraps_or_reuses_a_counter() {
    let root = private();
    let path = root.path().join("radio.json");
    let network = Uuid::new_v4();
    let mut last = initial(network);
    last.network_key.frame_counter = u32::MAX - 1;
    let mut state = security::Security::open(Some(&path), network, last).unwrap();
    state.next_counter().unwrap();
    assert_eq!(snapshot(&mut state).network_key.frame_counter, u32::MAX);
    assert!(state.next_counter().is_err());
    drop(state);
    let mut state = security::Security::open(Some(&path), network, initial(network)).unwrap();
    assert!(state.next_counter().is_err());
}
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
async fn start(path: &Path, network: Uuid, address: std::net::SocketAddr) -> Process {
    let mut child = Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"))
            .args([
                "--listen",
                &address.to_string(),
                "--network-id",
                &network.to_string(),
                "--devices",
                "2",
                "--security-state",
            ])
            .arg(path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    for _ in 0..150 {
        assert!(child.0.try_wait().unwrap().is_none());
        if tokio::net::TcpStream::connect(address).await.is_ok() {
            return child;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("emulator did not become ready")
}
async fn connect(address: std::net::SocketAddr, network: Uuid) -> tokio::net::TcpStream {
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    write_frame(
        &mut stream,
        &Request::Hello {
            network_id: network,
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        read_frame::<Reply, _>(&mut stream).await.unwrap(),
        Reply::Hello {
            security_backup: true,
            ..
        }
    ));
    stream
}
async fn capture(address: std::net::SocketAddr, network: Uuid) -> Backup {
    use std::io::Write;
    let mut stream = connect(address, network).await;
    let mut bytes = SecretBytes::default();
    loop {
        let offset = bytes.bytes().len();
        write_frame(&mut stream, &Request::Backup { offset })
            .await
            .unwrap();
        let Reply::Backup {
            offset: got,
            total,
            bytes: page,
        } = read_frame(&mut stream).await.unwrap()
        else {
            panic!("expected security page")
        };
        assert_eq!(got, offset);
        bytes.write_all(&page).unwrap();
        if bytes.bytes().len() == total {
            return Backup::read(&mut bytes.bytes()).unwrap();
        }
    }
}
#[tokio::test]
async fn emulator_security_tcp_export_survives_process_kill_without_key_or_counter_reuse() {
    tokio::time::timeout(Duration::from_secs(15),async{
        let root=private();let path=root.path().join("radio.json");let network=Uuid::new_v4();let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();let address=listener.local_addr().unwrap();drop(listener);
        let process=start(&path,network,address).await;let first=capture(address,network).await;
        let mut stream=connect(address,network).await;let id=Uuid::new_v4();write_frame(&mut stream,&Request::Execute{id,ieee:None,endpoint:None,action:"network.permit_join".into(),arguments:json!({"seconds":0})}).await.unwrap();
        assert!(matches!(read_frame::<Reply,_>(&mut stream).await.unwrap(),Reply::Completed{id:got,..} if got==id));drop(stream);let before=capture(address,network).await;drop(process);
        let _process=start(&path,network,address).await;let after=capture(address,network).await;
        assert!(first.network_key.key.same(&after.network_key.key));assert!(before.network_key.frame_counter>first.network_key.frame_counter);assert!(after.network_key.frame_counter>=before.network_key.frame_counter);
        for (a,b) in first.devices.iter().zip(&after.devices){assert_eq!(a.ieee_address,b.ieee_address);assert!(a.link_key.as_ref().unwrap().key.same(&b.link_key.as_ref().unwrap().key));}
    }).await.unwrap();
}

#[test]
fn restore_persists_network_keys_counter_floors_and_selected_channel() {
    let root = private();
    let path = root.path().join("radio.json");
    let network = Uuid::new_v4();
    let mut blank =
        security::Security::open_with_mode(Some(&path), network, initial(network), true).unwrap();
    assert!(!blank.formed);
    assert!(blank.snapshot().is_err());
    assert!(blank.next_counter().is_err());
    blank.check().unwrap();
    let mut source = initial(network);
    source.channel = 20;
    source.channel_mask = vec![20];
    source.network_key.frame_counter = 900;
    let mut bytes = SecretBytes::default();
    serde_json::to_writer(&mut bytes, &source).unwrap();
    blank.restore(network, source).unwrap();
    let first = snapshot(&mut blank);
    assert_eq!(first.network_key.frame_counter, 1156);
    blank
        .restore(network, Backup::read(&mut bytes.bytes()).unwrap())
        .unwrap();
    let second = snapshot(&mut blank);
    assert_eq!(second.network_key.frame_counter, 1412);
    assert!(second.network_key.key.same(&first.network_key.key));
    drop(blank);
    let mut restarted =
        security::Security::open_with_mode(Some(&path), network, initial(network), true).unwrap();
    assert!(restarted.formed);
    restarted.check().unwrap();
    let third = snapshot(&mut restarted);
    assert_eq!(third.channel, 20);
    assert!(zeesm::backup_radio::restored_matches(&second, &third));
}
#[test]
fn restore_rejects_overflow_and_keeps_persistence_failure_sticky() {
    let root = private();
    let path = root.path().join("radio.json");
    let network = Uuid::new_v4();
    let mut state = security::Security::open(Some(&path), network, initial(network)).unwrap();
    let before = fs::read(&path).unwrap();
    let mut source = initial(network);
    source.network_key.frame_counter = u32::MAX;
    assert!(state.restore(network, source).is_err());
    assert!(fs::read(&path).unwrap() == before);
    state.check().unwrap();
    let pending = root.path().join("radio.json.pending");
    fs::write(&pending, b"occupied").unwrap();
    assert!(state.restore(network, initial(network)).is_err());
    assert!(state.check().is_err());
    assert!(state.restore(network, initial(network)).is_err());
    assert!(state.snapshot().is_err());
    assert!(fs::read(&path).unwrap() == before);
}

#[test]
fn restore_retains_counter_floors_across_key_changes_and_process_restart() {
    use zeesm::coordinator_backup::{Device, LinkKey};
    let root = private();
    let path = root.path().join("radio.json");
    let network = Uuid::new_v4();
    let mut original = initial(network);
    original.devices.push(Device {
        ieee_address: Hex(2u64.to_be_bytes()),
        nwk_address: Some(Hex(2u16.to_be_bytes())),
        is_child: true,
        link_key: Some(LinkKey {
            key: Key::generate(),
            rx_counter: 0,
            tx_counter: 0,
        }),
    });
    let mut bytes = SecretBytes::default();
    serde_json::to_writer(&mut bytes, &original).unwrap();
    let mut state = security::Security::open(Some(&path), network, original).unwrap();
    for _ in 0..1000 {
        state.next_counter().unwrap();
    }
    state.value.devices[0].link_key.as_mut().unwrap().tx_counter = 900;
    state.value.devices[0].link_key.as_mut().unwrap().rx_counter = 800;
    let advanced = snapshot(&mut state);
    let mut different = bytes.parse().unwrap();
    different.network_key.key = Key::generate();
    different.devices[0].link_key.as_mut().unwrap().key = Key::generate();
    state.restore(network, different).unwrap();
    drop(state);
    let mut restarted =
        security::Security::open(Some(&path), network, bytes.parse().unwrap()).unwrap();
    restarted.restore(network, bytes.parse().unwrap()).unwrap();
    let returned = snapshot(&mut restarted);
    assert!(zeesm::backup_radio::restored_matches(&advanced, &returned));
    assert!(returned.network_key.frame_counter > advanced.network_key.frame_counter);
    assert_eq!(
        returned.devices[0].link_key.as_ref().unwrap().tx_counter,
        1156
    );
    assert_eq!(
        returned.devices[0].link_key.as_ref().unwrap().rx_counter,
        800
    );
}
#[test]
fn restore_refuses_to_evict_security_history_at_its_bound() {
    use sha2::{Digest, Sha256};
    let root = private();
    let path = root.path().join("radio.json");
    let network = Uuid::new_v4();
    let mut state = security::Security::open(Some(&path), network, initial(network)).unwrap();
    let original = snapshot(&mut state);
    let current = format!(
        "n/{}",
        hex::encode(Sha256::digest(original.network_key.key.bytes()))
    );
    drop(state);
    let mut bytes = SecretBytes::default();
    use std::io::Write;
    bytes.write_all(&fs::read(&path).unwrap()).unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(bytes.bytes()).unwrap();
    let floors = (0u32..)
        .map(|i| format!("n/{i:064x}"))
        .filter(|k| k != &current)
        .take(8008)
        .map(|k| (k, json!([1, 0])))
        .collect::<serde_json::Map<_, _>>();
    value["floors"] = floors.into();
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    let before = fs::read(&path).unwrap();
    let mut state = security::Security::open(Some(&path), network, initial(network)).unwrap();
    assert!(state.restore(network, original).is_err());
    assert!(fs::read(&path).unwrap() == before);
    state.check().unwrap();
}
