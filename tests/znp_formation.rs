#![cfg(feature = "radio-znp")]
//! ZNP network creation and erase against the ZNP emulator's Z-Stack NV and BDB model.
use std::process::{Child, Command, Stdio};
use tokio::time::{Duration, Instant};
use zeesm::{
    backends::{znp_formation::Session, znp_link::Link, znp_wire::SYS},
    config::NetworkConfig,
    formation::{Options, Plan},
};
#[path = "support/ports.rs"]
mod ports;
struct Radio {
    process: Child,
    config: NetworkConfig,
}
impl Drop for Radio {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
async fn radio(mode: &str) -> Radio {
    radio_at(mode, ports::allocate()).await
}
async fn radio_at(mode: &str, port: u16) -> Radio {
    radio_with(mode, port, &[]).await
}
async fn radio_with(mode: &str, port: u16, extra: &[&std::ffi::OsStr]) -> Radio {
    let process = Command::new(env!("CARGO_BIN_EXE_zeesm-znp-emulator"))
        .args([
            "--listen",
            &format!("127.0.0.1:{port}"),
            "--formation",
            mode,
        ])
        .args(extra)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let ready = Instant::now() + Duration::from_secs(5);
    while tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_err()
    {
        assert!(Instant::now() < ready, "emulator readiness timed out");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let config = serde_json::from_value(serde_json::json!({"id":uuid::Uuid::new_v4(),"name":"ZNP creation fixture","backend":"znp","transport":format!("tcp:127.0.0.1:{port}"),"mode":"attach"})).unwrap();
    Radio { process, config }
}
fn port(radio: &Radio) -> u16 {
    radio
        .config
        .transport
        .rsplit(':')
        .next()
        .unwrap()
        .parse()
        .unwrap()
}
fn expires() -> Instant {
    Instant::now() + Duration::from_secs(40)
}
async fn allowed() -> anyhow::Result<()> {
    Ok(())
}
fn plan(channel: u8, pan_id: u16) -> Plan {
    Plan::new(&Options {
        channel,
        pan_id: Some(pan_id),
        extended_pan_id: None,
        erase_existing: false,
        replace_network: false,
    })
    .unwrap()
}

#[tokio::test]
async fn znp_creation_forms_verifies_and_never_reforms() {
    let radio = radio("blank").await;
    let mut session = Session::open(&radio.config, expires()).await.unwrap();
    assert!(session.blank);
    assert!(session.firmware.starts_with("ZNP/"));
    let planned = plan(20, 0x4242);
    session
        .create_or_verify(&planned, allowed)
        .await
        .unwrap_or_else(|e| panic!("{e:#}"));
    drop(session);
    // Formed and marked configured: a later session verifies only.
    let mut session = Session::open(&radio.config, expires()).await.unwrap();
    assert!(!session.blank);
    session.create_or_verify(&planned, allowed).await.unwrap();
    assert!(
        session
            .create_or_verify(&plan(25, 0x4343), allowed)
            .await
            .is_err(),
        "an occupied coordinator is never formed again with a different plan"
    );
}

#[tokio::test]
async fn znp_erase_clears_another_network_before_creation() {
    let radio = radio("occupied").await;
    let mut session = Session::open(&radio.config, expires()).await.unwrap();
    assert!(!session.blank);
    session.erase().await.unwrap_or_else(|e| panic!("{e:#}"));
    assert!(session.blank);
    let planned = plan(15, 0x2222);
    session
        .create_or_verify(&planned, allowed)
        .await
        .unwrap_or_else(|e| panic!("{e:#}"));
    drop(session);
    let mut session = Session::open(&radio.config, expires()).await.unwrap();
    assert!(!session.blank);
    session.create_or_verify(&planned, allowed).await.unwrap();
}

/// A coordinator that keeps the connection across a soft reset and reports SYS_RESET_IND on
/// it: erase and creation reset it on the link they opened and wait for the indication,
/// without reconnecting, and the erased radio forms the planned network.
#[tokio::test]
async fn znp_reset_waits_for_the_restart_indication_on_the_open_connection() {
    let log = tempfile::tempdir().unwrap();
    let connections = log.path().join("connections");
    let radio = radio_with(
        "occupied",
        ports::allocate(),
        &[
            std::ffi::OsStr::new("--full-host-protocol"),
            std::ffi::OsStr::new("--connections"),
            connections.as_os_str(),
        ],
    )
    .await;
    let mut session = Session::open(&radio.config, expires()).await.unwrap();
    assert!(!session.blank);
    session.erase().await.unwrap_or_else(|e| panic!("{e:#}"));
    assert!(session.blank);
    let planned = plan(15, 0x2323);
    session
        .create_or_verify(&planned, allowed)
        .await
        .unwrap_or_else(|e| panic!("{e:#}"));
    drop(session);
    // The emulator accepts connections in order: the readiness probe's, then the session's.
    let accepted = std::fs::read_to_string(&connections)
        .unwrap()
        .lines()
        .count();
    assert_eq!(accepted, 2, "the resets reconnected");
}

/// NV items the startup-option cases read and write.
const EXTADDR: u16 = 0x0001;
const STARTUP_OPTION: u16 = 0x0003;
/// The emulator's factory address, and the address of the network created on the host stack in
/// the SLZB-Ultima3 bench (the EFR32's), most significant byte first.
const FACTORY: [u8; 8] = [0x00, 0x12, 0x4b, 0, 0, 0, 0, 0];
const NETWORK_ADDRESS: [u8; 8] = [0xec, 0xf6, 0x4c, 0xff, 0xfe, 0x12, 0x34, 0x56];
/// A host connection of its own to the emulated coordinator, as another host application opens.
async fn other_host(radio: &Radio) -> Link {
    let address = radio.config.transport.strip_prefix("tcp:").unwrap();
    Link::open(tokio::net::TcpStream::connect(address).await.unwrap())
}
fn soon() -> Instant {
    Instant::now() + Duration::from_secs(5)
}
/// NV item `id`, or none when it does not exist.
async fn nv_item(host: &Link, id: u16) -> Option<Vec<u8>> {
    let mut body = id.to_le_bytes().to_vec();
    body.push(0);
    let r = host.request(SYS, 0x08, body, soon()).await.unwrap().payload;
    (r[0] == 0).then(|| r[2..].to_vec())
}
/// Writes the whole of the existing item `id`.
async fn nv_write(host: &Link, id: u16, value: &[u8]) {
    let mut body = id.to_le_bytes().to_vec();
    body.extend(0u16.to_le_bytes());
    body.extend((value.len() as u16).to_le_bytes());
    body.extend(value);
    let r = host.request(SYS, 0x1d, body, soon()).await.unwrap();
    assert_eq!(r.payload, [0], "NV write of item {id:#06x}");
}
/// Deletes item `id` when it exists.
async fn nv_delete(host: &Link, id: u16) {
    let length = host
        .request(SYS, 0x13, id.to_le_bytes().to_vec(), soon())
        .await
        .unwrap()
        .payload;
    if length != [0, 0] {
        let mut body = id.to_le_bytes().to_vec();
        body.extend(&length);
        let r = host.request(SYS, 0x12, body, soon()).await.unwrap();
        assert_eq!(r.payload, [0], "NV delete of item {id:#06x}");
    }
}
/// The address the coordinator answers SYS_GET_EXTADDR with, most significant byte first.
async fn answered_address(host: &Link) -> [u8; 8] {
    let r = host.request(SYS, 4, vec![], soon()).await.unwrap().payload;
    let mut address: [u8; 8] = r.try_into().unwrap();
    address.reverse();
    address
}
/// NV byte order of an address.
fn little(address: [u8; 8]) -> Vec<u8> {
    address.into_iter().rev().collect()
}
/// A soft reset from another host: the coordinator restarts, closing that connection or
/// reporting its restart on it.
async fn soft_reset(host: Link) {
    host.reset(soon())
        .await
        .unwrap_or_else(|e| panic!("the coordinator did not restart: {e:#}"));
}
/// The emulator's arguments for zeesm's host protocol and for the one other host applications
/// use.
fn modes() -> [Vec<&'static std::ffi::OsStr>; 2] {
    [vec![], vec![std::ffi::OsStr::new("--full-host-protocol")]]
}

/// Z-Stack's startup options as Z-Stack 3.x.0 build 20260310 on a CC2674P10 showed them
/// (SLZB-Ultima3, 2026-10-15), in both host-protocol modes: after an erase's STARTUP_OPTION 0x03
/// and reset the item reads 0x02; an EXTADDR write is answered at once; a reset with 0x02
/// pending returns EXTADDR, in NV and as answered, to the factory address and keeps 0x02. A
/// formation clears the option, and the network and a written address then survive a reset.
#[tokio::test]
async fn znp_the_clear_state_option_stays_pending_until_a_formation() {
    for extra in modes() {
        let radio = radio_with("occupied", ports::allocate(), &extra).await;
        let mut session = Session::open(&radio.config, expires()).await.unwrap();
        session.erase().await.unwrap_or_else(|e| panic!("{e:#}"));
        drop(session);
        let host = other_host(&radio).await;
        assert_eq!(nv_item(&host, STARTUP_OPTION).await, Some(vec![0x02]));
        assert_eq!(answered_address(&host).await, FACTORY);
        nv_write(&host, EXTADDR, &little(NETWORK_ADDRESS)).await;
        assert_eq!(answered_address(&host).await, NETWORK_ADDRESS);
        soft_reset(host).await;
        let host = other_host(&radio).await;
        assert_eq!(answered_address(&host).await, FACTORY);
        assert_eq!(nv_item(&host, EXTADDR).await, Some(little(FACTORY)));
        assert_eq!(nv_item(&host, STARTUP_OPTION).await, Some(vec![0x02]));
        drop(host);

        let mut session = Session::open(&radio.config, expires()).await.unwrap();
        assert!(session.blank);
        session
            .create_or_verify(&plan(15, 0x2424), allowed)
            .await
            .unwrap_or_else(|e| panic!("{e:#}"));
        drop(session);
        let host = other_host(&radio).await;
        assert_eq!(nv_item(&host, STARTUP_OPTION).await, Some(vec![0]));
        nv_write(&host, EXTADDR, &little(NETWORK_ADDRESS)).await;
        soft_reset(host).await;
        let session = Session::open(&radio.config, expires()).await.unwrap();
        assert!(
            !session.blank,
            "the formed network did not survive the reset"
        );
        assert_eq!(session.ieee.0, NETWORK_ADDRESS);
    }
}

/// A radio erased by zeesm, or by another host application as zigpy-znp's
/// `reset_network_info` does (markers deleted, STARTUP_OPTION 0x03, reset; zigpy-znp 34098a5),
/// holds the clear-state option pending. It still takes the network's coordinator address, and
/// the address survives later resets.
#[tokio::test]
async fn znp_an_erased_radio_takes_the_network_address_and_keeps_it() {
    let network = zeesm::coordinator_backup::Hex(NETWORK_ADDRESS);
    for (extra, erased_by_zeesm) in modes().into_iter().zip([true, false]) {
        let radio = radio_with("occupied", ports::allocate(), &extra).await;
        if erased_by_zeesm {
            let mut session = Session::open(&radio.config, expires()).await.unwrap();
            session.erase().await.unwrap_or_else(|e| panic!("{e:#}"));
        } else {
            let host = other_host(&radio).await;
            for marker in [0x0f00, 0x0060, 0x005f, 0x0055] {
                nv_delete(&host, marker).await;
            }
            nv_write(&host, STARTUP_OPTION, &[0x03]).await;
            soft_reset(host).await;
        }
        let written =
            zeesm::backends::znp_restore::adopt_address(&radio.config, network, expires())
                .await
                .unwrap_or_else(|e| panic!("{e:#}"));
        assert!(written, "the address was not written");
        soft_reset(other_host(&radio).await).await;
        let session = Session::open(&radio.config, expires()).await.unwrap();
        assert!(session.blank);
        assert_eq!(session.ieee, network);
    }
}

/// Z-Stack saves the formed network to NV memory after it reports the started coordinator;
/// creation returns only once the saved network is the planned one, which Start and backups
/// read.
#[tokio::test]
async fn znp_creation_returns_after_the_formed_network_is_saved() {
    let radio = radio("occupied").await;
    let mut session = Session::open(&radio.config, expires()).await.unwrap();
    session.erase().await.unwrap_or_else(|e| panic!("{e:#}"));
    let planned = plan(20, 0x3a5c);
    session
        .create_or_verify(&planned, allowed)
        .await
        .unwrap_or_else(|e| panic!("{e:#}"));
    let ieee = session.ieee.external();
    drop(session);
    let saved = zeesm::backends::znp_restore::inspect(&radio.config, expires())
        .await
        .unwrap();
    assert_eq!(
        saved.identity,
        Some(zeesm::model::CoordinatorIdentity {
            coordinator_ieee: ieee,
            extended_pan_id: planned.extended_pan_id.external(),
            pan_id: 0x3a5c,
        })
    );
}

/// Z-Stack does not form a network with a PAN ID that a neighbour beacons on the formation
/// channel (CC2674P10, Z-Stack 3.x.0, 2026-10-13): the creation never starts a coordinator, ends
/// at its deadline and leaves the radio blank. The same PAN ID on another channel forms.
#[tokio::test]
async fn znp_creation_with_a_pan_id_heard_on_its_channel_never_forms() {
    let beaconing =
        ["--beaconing-channel", "20", "--beaconing-pan", "11037"].map(std::ffi::OsStr::new);
    let radio = radio_with("blank", ports::allocate(), &beaconing).await;
    let mut session = Session::open(&radio.config, Instant::now() + Duration::from_secs(15))
        .await
        .unwrap();
    assert!(
        session
            .create_or_verify(&plan(20, 0x2b1d), allowed)
            .await
            .is_err(),
        "a coordinator formed with a PAN ID heard on its channel"
    );
    drop(session);
    let mut session = Session::open(&radio.config, expires()).await.unwrap();
    assert!(session.blank);
    session
        .create_or_verify(&plan(25, 0x2b1d), allowed)
        .await
        .unwrap_or_else(|e| panic!("{e:#}"));
}

#[tokio::test]
async fn znp_creation_stops_when_authority_is_lost_before_writes() {
    let radio = radio("blank").await;
    let mut session = Session::open(&radio.config, expires()).await.unwrap();
    let denied = || async { Err(anyhow::anyhow!("creation authority expired")) };
    assert!(
        session
            .create_or_verify(&plan(20, 0x4242), denied)
            .await
            .is_err()
    );
    drop(session);
    assert!(Session::open(&radio.config, expires()).await.unwrap().blank);
}

/// The daemon against a formation-mode emulator, for attach after a coordinator restart.
struct Daemon {
    _dir: tempfile::TempDir,
    process: Child,
    client: reqwest::Client,
    url: String,
    token: String,
}
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
const NETWORK: &str = "6c1e2d3f-4a5b-4c6d-8e7f-90a1b2c3d4e5";
impl Daemon {
    async fn start(radio: &Radio) -> Self {
        Self::start_with(radio, "").await
    }
    /// Start with extra settings for the network, such as its recovery policy.
    async fn start_with(radio: &Radio, network: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let api = ports::allocate();
        let token = hex::encode(rand::random::<[u8; 32]>());
        let token_file = dir.path().join("token");
        std::fs::write(&token_file, &token).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let config = dir.path().join("zeesm.toml");
        std::fs::write(&config, format!("data_dir={:?}\n[device_setup]\nenabled=false\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:{api}\"\ntoken_file={:?}\n[[networks]]\nid=\"{NETWORK}\"\nname=\"Garden\"\nbackend=\"znp\"\ntransport=\"{}\"\nmode=\"attach\"\nautostart=false\n{network}", dir.path().join("data"), token_file, radio.config.transport)).unwrap();
        let process = Command::new(env!("CARGO_BIN_EXE_zeesm"))
            .args(["serve", "--config"])
            .arg(&config)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let d = Self {
            _dir: dir,
            process,
            client: reqwest::Client::new(),
            url: format!("http://127.0.0.1:{api}"),
            token,
        };
        d.wait(|n| n["state"] == "stopped").await;
        d
    }
    async fn network(&self) -> Option<serde_json::Value> {
        self.client
            .get(format!("{}/api/v1/networks/{NETWORK}", self.url))
            .bearer_auth(&self.token)
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()
    }
    async fn operation(&self, id: &str) -> serde_json::Value {
        self.client
            .get(format!("{}/api/v1/operations/{id}", self.url))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
    async fn wait(&self, done: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
        let until = Instant::now() + Duration::from_secs(40);
        loop {
            if let Some(n) = self.network().await
                && done(&n)
            {
                return n;
            }
            assert!(Instant::now() < until, "{:?}", self.network().await);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    async fn execute(&self, action: &str, arguments: serde_json::Value) -> serde_json::Value {
        self.execute_within(action, arguments, 60000).await
    }
    async fn execute_within(
        &self,
        action: &str,
        arguments: serde_json::Value,
        timeout_ms: u64,
    ) -> serde_json::Value {
        let revision = self.network().await.unwrap()["revision"].clone();
        let body = serde_json::json!({"request_id":uuid::Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),
            "target":{"kind":"network","id":NETWORK},"action":action,"arguments":arguments,"timeout_ms":timeout_ms,"expected_revision":revision});
        let receipt: serde_json::Value = self
            .client
            .post(format!("{}/api/v1/operations", self.url))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let id = receipt["operation_id"].as_str().unwrap().to_owned();
        loop {
            let op = self.operation(&id).await;
            if !matches!(op["status"].as_str(), Some("queued" | "running")) {
                return op;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    /// Applies the configuration file's text as `edit` changes it, through configuration.apply.
    async fn apply(&self, edit: impl FnOnce(String) -> String) -> serde_json::Value {
        let current: serde_json::Value = self
            .client
            .get(format!("{}/api/v1/configuration", self.url))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let document = edit(current["document"].as_str().unwrap().to_owned());
        assert_ne!(document, current["document"], "the edit changed nothing");
        let body = serde_json::json!({"request_id":uuid::Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),
            "target":{"kind":"service","id":"daemon"},"action":"configuration.apply","arguments":{"document":document},"timeout_ms":60000,"expected_revision":current["revision"]});
        let receipt: serde_json::Value = self
            .client
            .post(format!("{}/api/v1/operations", self.url))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let id = receipt["operation_id"].as_str().unwrap().to_owned();
        let until = Instant::now() + Duration::from_secs(60);
        loop {
            let op = self.operation(&id).await;
            if !matches!(op["status"].as_str(), Some("queued" | "running")) {
                return op;
            }
            assert!(Instant::now() < until, "{op}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}
/// A network created, run and stopped on `radio`, then a restore onto a radio at the same port
/// that loses power at the reset after its writes, so the restore stays unresolved. Returns the
/// daemon, the network's identity, the stopped record captured before the restore, the port
/// and the unresolved restore's operation.
async fn unresolved_restore() -> (
    Daemon,
    zeesm::model::CoordinatorIdentity,
    zeesm::coordinator_backup::Backup,
    u16,
    String,
    tempfile::TempDir,
) {
    let radio = radio("blank").await;
    let daemon = Daemon::start(&radio).await;
    let created = daemon
        .execute("network.create", serde_json::json!({"channel":20}))
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    assert_eq!(
        daemon.execute("network.start", serde_json::json!({})).await["status"],
        "succeeded"
    );
    let ready = daemon.wait(|n| n["state"] == "ready").await;
    let identity: zeesm::model::CoordinatorIdentity =
        serde_json::from_value(ready["coordinator_identity"].clone()).unwrap();
    let stopped = daemon.execute("network.stop", serde_json::json!({})).await;
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
    let (before, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config, &identity, expires())
            .await
            .unwrap();
    let port = port(&radio);
    drop(radio);
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("powered-off");
    let lost = radio_with(
        "blank",
        port,
        &[
            std::ffi::OsStr::new("--power-off-after-restore"),
            marker.as_os_str(),
        ],
    )
    .await;
    let interrupted = daemon
        .execute_within("network.recover", serde_json::json!({}), 20000)
        .await;
    assert_eq!(interrupted["status"], "unknown", "{interrupted}");
    assert_eq!(interrupted["error"]["code"], "restore_unresolved");
    assert!(marker.exists(), "the restore did not reach its final reset");
    drop(lost);
    let first = interrupted["operation_id"].as_str().unwrap().to_owned();
    (daemon, identity, before, port, first, dir)
}

/// The radio of an unresolved restore is reachable at another address now (seen on an
/// SLZB-Ultima3 whose old address went offline). The network's settings stay editable, and the
/// next recovery reviews the restore again against the radio there, replaces the unfinished one
/// and writes the network, which then starts.
#[tokio::test]
async fn znp_an_unresolved_restore_follows_its_radio_to_another_address() {
    let (daemon, identity, before, port, first, _dir) = unresolved_restore().await;
    let moved = radio("blank").await;
    let applied = daemon
        .apply(|text| text.replace(&format!("tcp:127.0.0.1:{port}"), &moved.config.transport))
        .await;
    assert_eq!(applied["status"], "succeeded", "{applied}");
    let restored = daemon
        .execute("network.recover", serde_json::json!({}))
        .await;
    assert_eq!(restored["status"], "succeeded", "{restored}");
    let replaced = daemon.operation(&first).await;
    assert_eq!(replaced["status"], "failed", "{replaced}");
    assert_eq!(
        replaced["error"]["code"], "restore_superseded",
        "{replaced}"
    );
    assert_eq!(replaced["error"]["replaced_by"], restored["operation_id"]);
    let (after, _) =
        zeesm::backends::znp_backup::capture_stopped(&moved.config, &identity, expires())
            .await
            .unwrap();
    assert!(zeesm::backup_radio::restored_matches(&before, &after));
    assert!(after.network_key.frame_counter >= before.network_key.frame_counter + 2_500);
    assert_eq!(
        daemon.execute("network.start", serde_json::json!({})).await["status"],
        "succeeded"
    );
    let ready = daemon.wait(|n| n["state"] == "ready").await;
    assert_eq!(ready["coordinator_identity"], serde_json::json!(identity));
}

/// A fresh network on the record of an unresolved restore ends that restore: the network gets
/// a new identity on the blank radio and starts, and the restore's receipt names the creation.
#[tokio::test]
async fn znp_a_fresh_network_ends_an_unresolved_restore() {
    let (daemon, identity, _before, port, first, _dir) = unresolved_restore().await;
    let _blank = radio_at("blank", port).await;
    let created = daemon
        .execute(
            "network.create",
            serde_json::json!({"channel":15,"replace_network":true}),
        )
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    let ended = daemon.operation(&first).await;
    assert_eq!(ended["status"], "failed", "{ended}");
    assert_eq!(ended["error"]["code"], "restore_superseded", "{ended}");
    assert_eq!(ended["error"]["replaced_by"], created["operation_id"]);
    let network = daemon.network().await.unwrap();
    assert!(network["lifecycle_operation"].is_null(), "{network}");
    assert_ne!(network["coordinator_identity"], serde_json::json!(identity));
    assert_eq!(
        daemon.execute("network.start", serde_json::json!({})).await["status"],
        "succeeded"
    );
    let ready = daemon.wait(|n| n["state"] == "ready").await;
    assert_eq!(ready["channel"], 15, "{ready}");
}

/// A fresh network for an unresolved restore whose radio now holds another Zigbee network (the
/// SLZB-Ultima3 on 2026-11-08, after Zigbee2MQTT formed one on it) is refused until the owner
/// also confirms erasing that network; the restore stays pending until then.
#[tokio::test]
async fn znp_a_fresh_network_erases_another_network_only_when_confirmed() {
    let (daemon, _identity, _before, port, first, _dir) = unresolved_restore().await;
    let _occupied = radio_at("occupied", port).await;
    let refused = daemon
        .execute(
            "network.create",
            serde_json::json!({"channel":20,"replace_network":true}),
        )
        .await;
    assert_eq!(refused["status"], "failed", "{refused}");
    assert_eq!(
        refused["error"]["code"], "coordinator_not_blank",
        "{refused}"
    );
    assert_eq!(daemon.operation(&first).await["status"], "unknown");
    assert_eq!(
        daemon.network().await.unwrap()["lifecycle_operation"],
        first
    );
    let created = daemon
        .execute(
            "network.create",
            serde_json::json!({"channel":20,"replace_network":true,"erase_existing":true}),
        )
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    let ended = daemon.operation(&first).await;
    assert_eq!(ended["error"]["code"], "restore_superseded", "{ended}");
    assert_eq!(
        daemon.execute("network.start", serde_json::json!({})).await["status"],
        "succeeded"
    );
    daemon.wait(|n| n["state"] == "ready").await;
}

/// Removing the network of an unresolved restore removes the restore with it, and the daemon
/// keeps serving (2026-11-08: the removal's settings failed to start and were rolled back).
#[tokio::test]
async fn znp_removing_a_network_removes_its_unresolved_restore() {
    let (daemon, _identity, _before, _port, _first, _dir) = unresolved_restore().await;
    let removed = daemon
        .execute("network.remove", serde_json::json!({}))
        .await;
    assert_eq!(removed["status"], "succeeded", "{removed}");
    let missing = daemon.network().await.unwrap();
    assert_eq!(missing["code"], "not_found", "{missing}");
}
/// Power-cycles the emulated coordinator: Z-Stack keeps NV and waits in the hold state.
async fn restart_coordinator(radio: &Radio) {
    use tokio::io::AsyncWriteExt;
    let address = radio.config.transport.strip_prefix("tcp:").unwrap();
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    // AREQ SYS_RESET_REQ (soft reset).
    let body = [0x01u8, 0x41, 0x00, 0x01];
    let fcs = body.iter().fold(0, |a, b| a ^ b);
    stream.write_all(&[0xfe]).await.unwrap();
    stream.write_all(&body).await.unwrap();
    stream.write_all(&[fcs]).await.unwrap();
    stream.flush().await.unwrap();
}

#[tokio::test]
async fn znp_attach_resumes_a_saved_network_after_the_coordinator_restarts() {
    let radio = radio("blank").await;
    let daemon = Daemon::start(&radio).await;
    let created = daemon
        .execute("network.create", serde_json::json!({"channel":20}))
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    assert_eq!(
        daemon.execute("network.start", serde_json::json!({})).await["status"],
        "succeeded"
    );
    let identity = daemon.wait(|n| n["state"] == "ready").await["coordinator_identity"].clone();
    restart_coordinator(&radio).await;
    let restarted = daemon
        .execute("network.restart", serde_json::json!({}))
        .await;
    assert_eq!(restarted["status"], "succeeded", "{restarted}");
    let network = daemon.wait(|n| n["state"] == "ready").await;
    assert_eq!(network["coordinator_identity"], identity);
    assert_eq!(network["channel"], 20);
}

/// The sequence that failed on a CC2674P10: erase another network, create, and start at once.
/// Start inspects the network Z-Stack saved; it must be the created one.
#[tokio::test]
async fn znp_start_right_after_erase_and_creation_runs_the_created_network() {
    let radio = radio("occupied").await;
    let daemon = Daemon::start(&radio).await;
    let created = daemon
        .execute(
            "network.create",
            serde_json::json!({"channel":20,"erase_existing":true}),
        )
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    let identity = daemon.network().await.unwrap()["coordinator_identity"].clone();
    assert!(identity["pan_id"].is_u64(), "{identity}");
    let started = daemon.execute("network.start", serde_json::json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = daemon.wait(|n| n["state"] == "ready").await;
    assert_eq!(ready["coordinator_identity"], identity);
    assert!(ready["diagnostic"].is_null(), "{ready}");
    assert_eq!(ready["channel"], 20);
}

#[tokio::test]
async fn znp_attach_never_starts_a_coordinator_without_a_saved_network() {
    let radio = radio("blank").await;
    let daemon = Daemon::start(&radio).await;
    // The radio's answer is final, so the Start ends with it instead of retrying until the
    // two minutes the web UI gives a Start.
    let asked = std::time::Instant::now();
    let start = daemon
        .execute_within("network.start", serde_json::json!({}), 120000)
        .await;
    assert!(asked.elapsed() < Duration::from_secs(30), "{start}");
    assert_eq!(start["status"], "failed", "{start}");
    assert_eq!(start["error"]["code"], "no_saved_network", "{start}");
    let network = daemon.network().await.unwrap();
    assert_eq!(network["state"], "stopped", "{network}");
    assert_eq!(network["diagnostic"], "no_saved_network", "{network}");
    drop(daemon);
    // Still factory-new: nothing was formed or started.
    assert!(Session::open(&radio.config, expires()).await.unwrap().blank);
}

#[tokio::test]
async fn znp_recovery_restores_a_replaced_coordinator_from_its_stop_checkpoint() {
    let radio = radio("blank").await;
    let daemon = Daemon::start(&radio).await;
    let created = daemon
        .execute("network.create", serde_json::json!({"channel":20}))
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    assert_eq!(
        daemon.execute("network.start", serde_json::json!({})).await["status"],
        "succeeded"
    );
    let ready = daemon.wait(|n| n["state"] == "ready").await;
    let identity: zeesm::model::CoordinatorIdentity =
        serde_json::from_value(ready["coordinator_identity"].clone()).unwrap();
    // Stopping captures the coordinator, including the device that joined on attach.
    let stopped = daemon.execute("network.stop", serde_json::json!({})).await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
    let (before, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config, &identity, expires())
            .await
            .unwrap();
    assert_eq!(before.devices.len(), 1);
    assert!(before.devices[0].link_key.is_some());
    // The coordinator is replaced by a factory-new one with the same address and firmware.
    let port = port(&radio);
    drop(radio);
    let radio = radio_at("blank", port).await;
    assert!(Session::open(&radio.config, expires()).await.unwrap().blank);
    let recovered = daemon
        .execute("network.recover", serde_json::json!({}))
        .await;
    assert_eq!(recovered["status"], "succeeded", "{recovered}");
    let (after, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config, &identity, expires())
            .await
            .unwrap();
    assert!(zeesm::backup_radio::restored_matches(&before, &after));
    assert!(after.network_key.frame_counter >= before.network_key.frame_counter + 2_500);
    let key = after.devices[0].link_key.as_ref().unwrap();
    assert!(
        key.key
            .same(&before.devices[0].link_key.as_ref().unwrap().key)
    );
    // The restored network starts with its identity.
    assert_eq!(
        daemon.execute("network.start", serde_json::json!({})).await["status"],
        "succeeded"
    );
    let restored = daemon.wait(|n| n["state"] == "ready").await;
    assert_eq!(
        restored["coordinator_identity"],
        ready["coordinator_identity"]
    );
    assert_eq!(restored["channel"], 20);

    // Under the default restore_blank policy, Start restores a second replacement by itself.
    let stopped = daemon.execute("network.stop", serde_json::json!({})).await;
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
    let (saved, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config, &identity, expires())
            .await
            .unwrap();
    drop(radio);
    let radio = radio_at("blank", port).await;
    let started = daemon.execute("network.start", serde_json::json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let automatic = daemon.wait(|n| n["state"] == "ready").await;
    assert_eq!(
        automatic["coordinator_identity"],
        ready["coordinator_identity"]
    );
    let stopped = daemon.execute("network.stop", serde_json::json!({})).await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    let (after, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config, &identity, expires())
            .await
            .unwrap();
    assert!(zeesm::backup_radio::restored_matches(&saved, &after));
    assert!(after.network_key.frame_counter >= saved.network_key.frame_counter + 2_500);
}

/// The ordinary replacement: a blank coordinator takes the network's backup while a router of
/// that network still beacons its PAN ID and extended PAN ID on the network's channel. Z-Stack
/// never starts a coordinator formed with an identity it hears there (CC2674P10, 2026-10-13), so
/// the restore must not form with the backup's identity; the readback and the started network
/// carry the backup's identity and channel.
#[tokio::test]
async fn znp_recovery_restores_while_a_router_beacons_the_networks_pan() {
    let radio = radio("blank").await;
    let daemon = Daemon::start(&radio).await;
    let created = daemon
        .execute(
            "network.create",
            serde_json::json!({"channel":20,"pan_id":0x2b1d,"extended_pan_id":"0x00124b00c0ffee01"}),
        )
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    assert_eq!(
        daemon.execute("network.start", serde_json::json!({})).await["status"],
        "succeeded"
    );
    let ready = daemon.wait(|n| n["state"] == "ready").await;
    let identity: zeesm::model::CoordinatorIdentity =
        serde_json::from_value(ready["coordinator_identity"].clone()).unwrap();
    assert_eq!(
        (identity.pan_id, identity.extended_pan_id.as_str()),
        (0x2b1d, "0x00124b00c0ffee01")
    );
    let stopped = daemon.execute("network.stop", serde_json::json!({})).await;
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
    let (before, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config, &identity, expires())
            .await
            .unwrap();
    assert_eq!(before.devices.len(), 1);

    let port = port(&radio);
    drop(radio);
    let beaconing = [
        "--beaconing-channel",
        "20",
        "--beaconing-pan",
        "11037",
        "--beaconing-extended-pan",
        "00124b00c0ffee01",
    ]
    .map(std::ffi::OsStr::new);
    let radio = radio_with("blank", port, &beaconing).await;
    assert!(Session::open(&radio.config, expires()).await.unwrap().blank);
    let recovered = daemon
        .execute("network.recover", serde_json::json!({}))
        .await;
    assert_eq!(recovered["status"], "succeeded", "{recovered}");
    let (after, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config, &identity, expires())
            .await
            .unwrap();
    assert_eq!(after.identity(), identity);
    assert_eq!(
        (after.channel, &after.channel_mask, after.nwk_update_id),
        (20, &before.channel_mask, before.nwk_update_id)
    );
    assert!(zeesm::backup_radio::restored_matches(&before, &after));
    assert!(after.network_key.frame_counter >= before.network_key.frame_counter + 2_500);
    assert_eq!(
        daemon.execute("network.start", serde_json::json!({})).await["status"],
        "succeeded"
    );
    let restored = daemon.wait(|n| n["state"] == "ready").await;
    assert_eq!(
        restored["coordinator_identity"],
        ready["coordinator_identity"]
    );
    assert_eq!(restored["channel"], 20);
}

#[tokio::test]
async fn znp_recovery_reconciles_a_restore_interrupted_before_its_readback() {
    let radio = radio("blank").await;
    let daemon = Daemon::start(&radio).await;
    let created = daemon
        .execute("network.create", serde_json::json!({"channel":20}))
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    assert_eq!(
        daemon.execute("network.start", serde_json::json!({})).await["status"],
        "succeeded"
    );
    let ready = daemon.wait(|n| n["state"] == "ready").await;
    let identity: zeesm::model::CoordinatorIdentity =
        serde_json::from_value(ready["coordinator_identity"].clone()).unwrap();
    let stopped = daemon.execute("network.stop", serde_json::json!({})).await;
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
    let (before, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config, &identity, expires())
            .await
            .unwrap();
    // The replacement loses power at the reset after the restore's writes, so the writer
    // cannot read its result back before the deadline.
    let port = port(&radio);
    drop(radio);
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("powered-off");
    let radio = radio_with(
        "blank",
        port,
        &[
            std::ffi::OsStr::new("--power-off-after-restore"),
            marker.as_os_str(),
        ],
    )
    .await;
    let interrupted = daemon
        .execute_within("network.recover", serde_json::json!({}), 20000)
        .await;
    assert_eq!(interrupted["status"], "unknown", "{interrupted}");
    assert_eq!(interrupted["error"]["code"], "restore_unresolved");
    assert!(marker.exists(), "the restore did not reach its final reset");
    let first = interrupted["operation_id"].as_str().unwrap();
    let network = daemon.network().await.unwrap();
    assert_eq!(network["lifecycle_operation"], first, "{network}");

    // Power returns with the written network; recovery verifies it by readback only, since
    // the writer refuses an occupied coordinator.
    std::fs::remove_file(&marker).unwrap();
    assert!(!Session::open(&radio.config, expires()).await.unwrap().blank);
    let reconciled = daemon
        .execute("network.recover", serde_json::json!({}))
        .await;
    assert_eq!(reconciled["status"], "succeeded", "{reconciled}");
    assert_eq!(reconciled["result"]["restored_operation_id"], first);
    assert_eq!(daemon.operation(first).await["status"], "succeeded");
    let (after, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config, &identity, expires())
            .await
            .unwrap();
    assert!(zeesm::backup_radio::restored_matches(&before, &after));
    assert!(after.network_key.frame_counter >= before.network_key.frame_counter + 2_500);
    assert_eq!(
        daemon.execute("network.start", serde_json::json!({})).await["status"],
        "succeeded"
    );
    let restored = daemon.wait(|n| n["state"] == "ready").await;
    assert_eq!(
        restored["coordinator_identity"],
        ready["coordinator_identity"]
    );
}

/// A restore interrupted after forming its temporary network leaves that network on the radio
/// (2026-10-22: a Start whose 30-second deadline ended there on the owner's SLZB-Ultima3). The
/// resumed restore recognizes it by the restore's operation, erases it and writes the network
/// again, where it was refused as an occupied radio before.
#[tokio::test]
async fn znp_recovery_erases_its_own_temporary_network_and_writes_again() {
    let radio = radio("blank").await;
    let daemon = Daemon::start(&radio).await;
    let created = daemon
        .execute("network.create", serde_json::json!({"channel":20}))
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    assert_eq!(
        daemon.execute("network.start", serde_json::json!({})).await["status"],
        "succeeded"
    );
    let ready = daemon.wait(|n| n["state"] == "ready").await;
    let identity: zeesm::model::CoordinatorIdentity =
        serde_json::from_value(ready["coordinator_identity"].clone()).unwrap();
    let stopped = daemon.execute("network.stop", serde_json::json!({})).await;
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
    let (before, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config, &identity, expires())
            .await
            .unwrap();
    // The replacement loses power at the reset after the restore formed its temporary network.
    let port = port(&radio);
    drop(radio);
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("powered-off");
    let radio = radio_with(
        "blank",
        port,
        &[
            std::ffi::OsStr::new("--power-off-after-formation"),
            marker.as_os_str(),
        ],
    )
    .await;
    let interrupted = daemon
        .execute_within("network.recover", serde_json::json!({}), 20000)
        .await;
    assert_eq!(interrupted["status"], "unknown", "{interrupted}");
    assert_eq!(interrupted["error"]["code"], "restore_unresolved");
    assert!(
        marker.exists(),
        "the restore did not reach the reset after its formation"
    );
    let first: uuid::Uuid = interrupted["operation_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    // Power returns with the temporary network, whose identity follows from the operation.
    std::fs::remove_file(&marker).unwrap();
    let held = zeesm::backends::znp_restore::inspect(&radio.config, expires())
        .await
        .unwrap();
    assert_eq!(
        held.identity,
        Some(zeesm::backends::znp_restore::temporary_identity(
            &before, first
        ))
    );
    let resumed = daemon
        .execute("network.recover", serde_json::json!({}))
        .await;
    assert_eq!(resumed["status"], "succeeded", "{resumed}");
    assert_eq!(
        resumed["result"]["restored_operation_id"],
        first.to_string()
    );
    assert_eq!(
        resumed["result"]["temporary_network_erased"], true,
        "{resumed}"
    );
    assert_eq!(
        daemon.operation(&first.to_string()).await["status"],
        "succeeded"
    );
    let (after, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config, &identity, expires())
            .await
            .unwrap();
    assert!(zeesm::backup_radio::restored_matches(&before, &after));
    assert!(after.network_key.frame_counter >= before.network_key.frame_counter + 2_500);
    assert_eq!(
        daemon.execute("network.start", serde_json::json!({})).await["status"],
        "succeeded"
    );
    let restored = daemon.wait(|n| n["state"] == "ready").await;
    assert_eq!(
        restored["coordinator_identity"],
        ready["coordinator_identity"]
    );
}

/// Start finds the Z-Stack radio blank and reports both ways back without writing anything.
/// Restoring the last backup and starting a fresh network on the same record both work; a
/// fresh network is never formed on an occupied radio.
#[tokio::test]
async fn znp_blank_radio_restores_or_starts_fresh_on_the_same_record() {
    let radio = radio("blank").await;
    let daemon = Daemon::start_with(&radio, "recovery=\"manual\"\n").await;
    let created = daemon
        .execute("network.create", serde_json::json!({"channel":20}))
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    assert_eq!(
        daemon.execute("network.start", serde_json::json!({})).await["status"],
        "succeeded"
    );
    let original = daemon.wait(|n| n["state"] == "ready").await;
    let stopped = daemon.execute("network.stop", serde_json::json!({})).await;
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
    let port = port(&radio);
    drop(radio);
    let radio = radio_at("blank", port).await;
    let started = daemon.execute("network.start", serde_json::json!({})).await;
    assert_eq!(started["status"], "failed", "{started}");
    assert_eq!(started["error"]["code"], "blank_radio", "{started}");
    let choices = &started["error"]["details"];
    assert_eq!(choices["checkpoint"]["available"], true, "{started}");
    assert_eq!(choices["create_new"]["available"], true, "{started}");
    assert_eq!(choices["archive"]["available"], true, "{started}");
    let n = daemon.network().await.unwrap();
    assert_eq!(n["diagnostic"], "blank_radio", "{n}");
    // The manual policy wrote nothing.
    assert!(Session::open(&radio.config, expires()).await.unwrap().blank);

    // Restore the last backup.
    let recovered = daemon
        .execute("network.recover", serde_json::json!({}))
        .await;
    assert_eq!(recovered["status"], "succeeded", "{recovered}");
    assert!(daemon.network().await.unwrap()["blank_radio"].is_null());
    assert_eq!(
        daemon.execute("network.start", serde_json::json!({})).await["status"],
        "succeeded"
    );
    let restored = daemon.wait(|n| n["state"] == "ready").await;
    assert_eq!(
        restored["coordinator_identity"],
        original["coordinator_identity"]
    );

    // Blank again: start a fresh network on the record.
    assert_eq!(
        daemon.execute("network.stop", serde_json::json!({})).await["status"],
        "succeeded"
    );
    drop(radio);
    let radio = radio_at("blank", port).await;
    let started = daemon.execute("network.start", serde_json::json!({})).await;
    assert_eq!(started["error"]["code"], "blank_radio", "{started}");
    let fresh = daemon
        .execute(
            "network.create",
            serde_json::json!({"channel":20,"replace_network":true}),
        )
        .await;
    assert_eq!(fresh["status"], "succeeded", "{fresh}");
    let replaced = daemon.network().await.unwrap();
    assert!(replaced["blank_radio"].is_null(), "{replaced}");
    assert_ne!(
        replaced["coordinator_identity"]["extended_pan_id"],
        original["coordinator_identity"]["extended_pan_id"]
    );
    assert_eq!(
        daemon.execute("network.start", serde_json::json!({})).await["status"],
        "succeeded"
    );
    let ready = daemon.wait(|n| n["state"] == "ready").await;
    assert_eq!(
        ready["coordinator_identity"],
        replaced["coordinator_identity"]
    );

    // The radio now holds that network: another fresh network is refused and nothing erased.
    assert_eq!(
        daemon.execute("network.stop", serde_json::json!({})).await["status"],
        "succeeded"
    );
    let refused = daemon
        .execute(
            "network.create",
            serde_json::json!({"channel":20,"replace_network":true}),
        )
        .await;
    assert_eq!(refused["status"], "failed", "{refused}");
    assert_eq!(
        refused["error"]["code"], "coordinator_not_blank",
        "{refused}"
    );
    assert_eq!(
        daemon.network().await.unwrap()["coordinator_identity"],
        replaced["coordinator_identity"]
    );
    drop(radio);
}
