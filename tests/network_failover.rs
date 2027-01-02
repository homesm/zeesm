//! Backup-coordinator failover against EmberZNet emulators. The main radio is stopped to make
//! it unreachable; reconnection gives up after its limit and the latest snapshot is restored
//! onto the backup radio. Restarting the main emulator models the main radio answering again
//! while it still holds the network.
#![cfg(feature = "radio-ezsp")]
use chrono::{Duration, Utc};
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration as Wait, Instant},
};
use tempfile::TempDir;
use uuid::Uuid;
use zeesm::backup_native_ember::Native;

const NETWORK: &str = "8d0e6f3a-2b4c-4d1e-9a7f-3c5b2e1d0f9a";
const MAIN: &str = "1a6c2e4f-7b3d-4e5a-8c9b-0d1e2f3a4b5c";
const BACKUP: &str = "2b7d3f5a-8c4e-4f6b-9dac-1e2f3a4b5c6d";
const OTHER_ADDRESS: &str = "00124b00ffeeddcc";
#[path = "support/ports.rs"]
mod ports;

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn emulator(port: u16, extra: &[&str]) -> Process {
    Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"))
            .args(["--listen", &format!("127.0.0.1:{port}"), "--fragment"])
            .args(extra)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    )
}
/// An emulator on a port it chooses and reports, for a radio's first start.
async fn fresh_emulator(extra: &[&str]) -> (Process, u16) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"));
    command
        .arg("--fragment")
        .args(extra)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (child, port) = ports::listen(&mut command, "zeesm-ezsp-emulator").await;
    (Process(child), port)
}
fn radio_config(port: u16) -> zeesm::config::NetworkConfig {
    serde_json::from_value(json!({"id":Uuid::new_v4(),"name":"radio","backend":"ember","transport":format!("tcp:127.0.0.1:{port}"),"mode":"attach"})).unwrap()
}
/// Reads a radio's state the way creation does: address and whether it holds a network.
async fn inspect(port: u16) -> zeesm::backends::ezsp_backup::formation::Inspection {
    zeesm::backends::ezsp_backup::formation::inspect(
        &radio_config(port),
        tokio::time::Instant::now() + Wait::from_secs(10),
    )
    .await
    .unwrap()
}
async fn listening(port: u16) {
    for _ in 0..1500 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            return;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    panic!("emulator did not listen");
}

struct World {
    dir: TempDir,
    config: PathBuf,
    daemon: Option<Process>,
    main: Option<Process>,
    _backup: Process,
    main_port: u16,
    backup_port: u16,
    audit: PathBuf,
    client: Client,
    url: String,
    token: String,
    /// The daemon has started once; only a first start may move to a fresh API port.
    started: bool,
}
impl World {
    /// `backup` adds emulator options for the backup radio; `policy` adds network settings.
    async fn start(backup: &[&str], policy: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let api = ports::allocate();
        let token = hex::encode(rand::random::<[u8; 32]>());
        let token_path = dir.path().join("token");
        std::fs::write(&token_path, &token).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let audit = dir.path().join("backup-audit");
        let config = dir.path().join("zeesm.toml");
        let (main, main_port) = fresh_emulator(&[]).await;
        let mut options = vec!["--no-network", "--restore-audit"];
        let audit_text = audit.to_string_lossy().into_owned();
        options.push(&audit_text);
        options.extend(backup);
        let (backup, backup_port) = fresh_emulator(&options).await;
        std::fs::write(&config, format!("schema_version=1\ndata_dir={:?}\n[backup]\nautomatic_refresh=false\n[device_setup]\nenabled=false\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:{api}\"\ntoken_file={:?}\n[[coordinators]]\nid=\"{MAIN}\"\nname=\"Main radio\"\nbackend=\"ember\"\ntransport=\"tcp:127.0.0.1:{main_port}\"\n[[coordinators]]\nid=\"{BACKUP}\"\nname=\"Backup radio\"\nbackend=\"ember\"\ntransport=\"tcp:127.0.0.1:{backup_port}\"\n[[networks]]\nid=\"{NETWORK}\"\nname=\"Failover fixture\"\ncoordinator_id=\"{MAIN}\"\nmode=\"attach\"\nreconnect_limit_seconds=10\nbackup_coordinator_id=\"{BACKUP}\"\n{policy}", dir.path().join("data").to_string_lossy(), token_path.to_string_lossy())).unwrap();
        let mut w = Self {
            dir,
            config,
            daemon: None,
            main: Some(main),
            _backup: backup,
            main_port,
            backup_port,
            audit,
            client: Client::builder()
                .pool_idle_timeout(Wait::from_secs(1))
                .build()
                .unwrap(),
            url: format!("http://127.0.0.1:{api}"),
            token,
            started: false,
        };
        w.start_daemon().await;
        w.until(Wait::from_secs(40), "network ready", |n| {
            n["state"] == "ready"
        })
        .await;
        w.devices().await;
        w
    }
    async fn start_daemon(&mut self) {
        let child = ports::world_daemon(
            &self.config,
            self.dir.path(),
            &mut self.url,
            &mut self.started,
            None,
        )
        .await;
        self.daemon = Some(Process(child));
    }
    async fn restart_daemon(&mut self) {
        self.daemon = None;
        self.start_daemon().await;
        for _ in 0..300 {
            if self.try_get("/api/v1/networks").await.is_some() {
                return;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        panic!("daemon did not restart");
    }
    async fn devices(&self) {
        for _ in 0..200 {
            if self.try_get("/api/v1/resources").await.is_some_and(|v| {
                v["items"][0]["components"]
                    .as_array()
                    .is_some_and(|c| c.iter().any(|c| c["key"] == "output"))
            }) {
                return;
            }
            tokio::time::sleep(Wait::from_millis(200)).await;
        }
        panic!("fixture devices were not discovered");
    }
    fn stop_main(&mut self) {
        self.main = None;
    }
    async fn restart_main(&mut self) {
        self.main = Some(emulator(self.main_port, &[]));
        listening(self.main_port).await;
    }
    async fn try_get(&self, path: &str) -> Option<Value> {
        let response = self
            .client
            .get(format!("{}{path}", self.url))
            .bearer_auth(&self.token)
            .send()
            .await
            .ok()?;
        (response.status() == 200).then_some(())?;
        response.json().await.ok()
    }
    async fn get(&self, path: &str) -> Value {
        self.try_get(path)
            .await
            .unwrap_or_else(|| panic!("GET {path} failed"))
    }
    async fn network(&self) -> Value {
        self.get(&format!("/api/v1/networks/{NETWORK}")).await
    }
    async fn until(&self, limit: Wait, what: &str, check: impl Fn(&Value) -> bool) -> Value {
        let started = Instant::now();
        let mut last = Value::Null;
        while started.elapsed() < limit {
            if let Some(n) = self.try_get(&format!("/api/v1/networks/{NETWORK}")).await {
                if check(&n) {
                    return n;
                }
                last = n;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        panic!("{what} not reached within {limit:?}; last network: {last}");
    }
    async fn submit(&self, body: &Value) -> Value {
        for _ in 0..50 {
            let mut body = body.clone();
            body["request_id"] = json!(Uuid::new_v4());
            body["admit_before"] = json!(
                (Utc::now() + Duration::seconds(30))
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
            );
            let response = self
                .client
                .post(format!("{}/api/v1/operations", self.url))
                .bearer_auth(&self.token)
                .json(&body)
                .send()
                .await
                .unwrap();
            let status = response.status().as_u16();
            let value: Value = response.json().await.unwrap_or_default();
            if status == 202 {
                return self.complete(value["operation_id"].as_str().unwrap()).await;
            }
            if status == 428 || (status == 409 && value["code"] != "management_busy") {
                return value;
            }
            assert!(matches!(status, 409 | 429 | 503), "{status}: {value}");
            tokio::time::sleep(Wait::from_millis(200)).await;
        }
        panic!("request was not admitted: {body}");
    }
    async fn complete(&self, id: &str) -> Value {
        for _ in 0..600 {
            let op = self.get(&format!("/api/v1/operations/{id}")).await;
            if !["queued", "running"].contains(&op["status"].as_str().unwrap()) {
                return op;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        panic!("operation {id} did not finish");
    }
    async fn network_action(&self, action: &str) -> Value {
        let revision = self.network().await["revision"].clone();
        self.submit(&json!({"target":{"kind":"network","id":NETWORK},"action":action,"arguments":{},"timeout_ms":60000,"expected_revision":revision}))
            .await
    }
    /// Submits an operation and returns its admission receipt (or the refusal) without
    /// waiting.
    async fn admit(&self, mut body: Value) -> Value {
        body["request_id"] = json!(Uuid::new_v4());
        body["admit_before"] = json!(
            (Utc::now() + Duration::seconds(30))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        );
        let response = self
            .client
            .post(format!("{}/api/v1/operations", self.url))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        response.json().await.unwrap_or_default()
    }
    async fn switch_works(&self) {
        let resources = self.get("/api/v1/resources").await;
        let component = resources["items"][0]["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["key"] == "output")
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        for on in [true, false] {
            let op = self
                .submit(&json!({"target":{"kind":"component","id":component},"action":"switch.set","arguments":{"on":on},"timeout_ms":5000}))
                .await;
            assert_eq!(op["status"], "succeeded", "{op}");
        }
    }
    fn checkpoint(&self) -> (Value, Native) {
        let db = rusqlite::Connection::open(self.dir.path().join("data/zeesm.sqlite")).unwrap();
        let (metadata, body): (String, Vec<u8>) = db
            .query_row(
                "SELECT metadata, body FROM coordinator_checkpoints WHERE slot=0",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        (
            serde_json::from_str(&metadata).unwrap(),
            Native::read(&mut body.as_slice()).unwrap(),
        )
    }
    fn audit(&self) -> Vec<String> {
        std::fs::read_to_string(&self.audit)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
    /// Takes the live snapshot the switch restores, as automatic refresh would.
    async fn snapshot(&self) -> (Value, Native) {
        let op = self.network_action("network.backup").await;
        assert_eq!(op["status"], "succeeded", "{op}");
        let (metadata, native) = self.checkpoint();
        assert_eq!(metadata["restorable"], false, "a live snapshot");
        assert!(native.extra.counter_bound.is_none());
        (metadata, native)
    }
    /// Stops the main radio and waits for the network to come up on its backup radio.
    async fn fail_over(&mut self) -> Value {
        let lost = Instant::now();
        self.stop_main();
        let n = self
            .until(Wait::from_secs(90), "running on the backup radio", |n| {
                n["state"] == "ready" && n["on_backup"].is_object()
            })
            .await;
        let elapsed = lost.elapsed();
        eprintln!("main radio lost; ready on the backup radio after {elapsed:?}");
        assert!(elapsed >= Wait::from_secs(10), "{elapsed:?}");
        n
    }
}
impl World {
    /// The latest automatic switch receipt, read in full (listings carry compact metadata).
    async fn failover_operation(&self) -> Value {
        let ops = self.get("/api/v1/operations?limit=50").await;
        let id = ops["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|op| op["action"] == "network.failover")
            .unwrap_or_else(|| panic!("no failover receipt: {ops}"))["operation_id"]
            .as_str()
            .unwrap()
            .to_owned();
        self.get(&format!("/api/v1/operations/{id}")).await
    }
}

/// Automatic switch, the main radio taken off the network when it answers again, devices
/// controlled on both radios and the manual move back, which leaves the backup radio blank.
#[tokio::test]
async fn ember_fails_over_to_backup_radio_and_moves_back() {
    // A slow erase of the backup radio after moving back exposes any early final receipt.
    let mut w = World::start(&["--erase-delay-ms", "3000"], "").await;
    let before = w.network().await;
    let (source_metadata, source) = w.snapshot().await;
    let lost_at = Utc::now();
    let n = w.fail_over().await;
    let run = &n["on_backup"];
    assert_eq!(run["main_coordinator_id"], MAIN);
    assert_eq!(run["backup_coordinator_id"], BACKUP);
    assert_eq!(run["address"], "same");
    assert_eq!(n["coordinator_id"], BACKUP);
    assert_eq!(n["coordinator_name"], "Backup radio");
    assert_eq!(n["coordinator_identity"], before["coordinator_identity"]);
    assert!(n["error"].is_null(), "{n}");
    let op = w.failover_operation().await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["address"], "same");
    // One verified restore onto the backup radio: initial security and formation once each.
    let writes = w.audit();
    assert_eq!(
        writes.iter().filter(|v| *v == "0068").count(),
        1,
        "{writes:?}"
    );
    assert_eq!(
        writes.iter().filter(|v| *v == "001e").count(),
        1,
        "{writes:?}"
    );
    // Counters start above the snapshot by the measured rule for the time since it.
    let (metadata, restored) = w.checkpoint();
    assert_eq!(metadata["coordinator_id"], BACKUP);
    let captured =
        chrono::DateTime::parse_from_rfc3339(source_metadata["captured_at"].as_str().unwrap())
            .unwrap();
    // The bound is computed after the main radio was lost, so at least this much time.
    let elapsed = (lost_at - captured.with_timezone(&Utc)).num_milliseconds() as u32;
    assert!(
        restored.coordinator.network_key.frame_counter
            > source.coordinator.network_key.frame_counter + elapsed + 60_000 + 1024 + (1 << 23),
        "{} after {}",
        restored.coordinator.network_key.frame_counter,
        source.coordinator.network_key.frame_counter
    );
    // The same address adds the fixed margin against a main radio still counting on air.
    assert!(
        restored.extra.aps_frame_counter > source.extra.aps_frame_counter + elapsed + (1 << 23)
    );
    assert!(
        source
            .coordinator
            .network_key
            .key
            .same(&restored.coordinator.network_key.key)
    );
    w.devices().await;
    w.switch_works().await;
    assert_eq!(n["on_backup"]["main_radio"], "unreachable");

    // Moving back needs the main radio answering again.
    let refused = w.network_action("network.stop").await;
    assert_eq!(refused["status"], "succeeded", "{refused}");
    let refused = w.network_action("network.move_back").await;
    assert_eq!(refused["code"], "main_radio_unreachable", "{refused}");
    let start = w.network_action("network.start").await;
    assert_eq!(start["status"], "succeeded", "{start}");

    // The main radio returns still holding the network: it is reset, never erased.
    w.restart_main().await;
    let stopped = w
        .until(Wait::from_secs(90), "main radio stopped", |n| {
            n["on_backup"]["main_radio"] == "stopped"
        })
        .await;
    assert_eq!(stopped["state"], "ready");
    assert!(
        !inspect(w.main_port).await.blank,
        "the older copy on the main radio was erased before a move back"
    );
    w.switch_works().await;

    // Move back: Stop saves the final bounded state, which the main radio receives.
    let stop = w.network_action("network.stop").await;
    assert_eq!(stop["status"], "succeeded", "{stop}");
    let (_, stopped) = w.checkpoint();
    let bound = stopped.extra.counter_bound.expect("stopped bound");
    // While the backup radio is still being erased the receipt stays running with the
    // restore recovered and no result; the first final receipt already carries the erase.
    let revision = w.network().await["revision"].clone();
    let accepted = w
        .admit(json!({"target":{"kind":"network","id":NETWORK},"action":"network.move_back","arguments":{},"timeout_ms":60000,"expected_revision":revision}))
        .await;
    let id = accepted["operation_id"]
        .as_str()
        .expect("move back admitted")
        .to_owned();
    let mut recovered = 0;
    let back = loop {
        let op = w.get(&format!("/api/v1/operations/{id}")).await;
        if !matches!(op["status"].as_str(), Some("queued" | "running")) {
            break op;
        }
        if op["progress"]["stage"] == "recovered" {
            assert!(op["result"].is_null(), "early result while erasing: {op}");
            recovered += 1;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    };
    assert!(
        recovered >= 10,
        "the 3-second erase was not observed as running: {recovered}"
    );
    assert_eq!(back["status"], "succeeded", "{back}");
    assert_eq!(back["result"]["backup_erased"], true, "{back}");
    tokio::time::sleep(Wait::from_secs(1)).await;
    let again = w
        .get(&format!(
            "/api/v1/operations/{}",
            back["operation_id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(again["status"], back["status"]);
    assert_eq!(again["result"], back["result"]);
    let n = w
        .until(Wait::from_secs(40), "ready on the main radio", |n| {
            n["state"] == "ready"
        })
        .await;
    assert!(n["on_backup"].is_null(), "{n}");
    assert_eq!(n["coordinator_id"], MAIN);
    assert_eq!(n["coordinator_identity"], before["coordinator_identity"]);
    let (metadata, home) = w.checkpoint();
    assert_eq!(metadata["coordinator_id"], MAIN);
    assert!(home.coordinator.network_key.frame_counter >= bound.network);
    assert!(
        inspect(w.backup_port).await.blank,
        "backup radio keeps a copy"
    );
    w.devices().await;
    w.switch_works().await;
}

/// A backup radio with its own address: without takeover it keeps it (and the network answers
/// with it, across a daemon restart); with takeover it is permanently given the network's.
#[tokio::test]
async fn ember_backup_radio_address_kept_or_taken_over() {
    let mut w = World::start(&["--ieee", OTHER_ADDRESS], "").await;
    let before = w.network().await;
    w.snapshot().await;
    let n = w.fail_over().await;
    assert_eq!(n["on_backup"]["address"], "changed");
    assert_eq!(
        n["coordinator_identity"]["coordinator_ieee"],
        format!("0x{OTHER_ADDRESS}")
    );
    assert_eq!(
        n["coordinator_identity"]["extended_pan_id"],
        before["coordinator_identity"]["extended_pan_id"]
    );
    assert_eq!(
        w.checkpoint().1.coordinator.coordinator_ieee.external(),
        format!("0x{OTHER_ADDRESS}")
    );
    w.switch_works().await;
    // A restart keeps the network on its backup radio and keeps trying the main radio.
    w.restart_daemon().await;
    let n = w
        .until(Wait::from_secs(40), "ready on backup after restart", |n| {
            n["state"] == "ready"
        })
        .await;
    assert_eq!(n["coordinator_id"], BACKUP);
    assert_eq!(n["on_backup"]["main_radio"], "unreachable");
    w.devices().await;
    w.switch_works().await;
    drop(w);

    let mut w = World::start(&["--ieee", OTHER_ADDRESS], "backup_takes_address=true\n").await;
    let before = w.network().await;
    w.snapshot().await;
    let n = w.fail_over().await;
    assert_eq!(n["on_backup"]["address"], "taken_over");
    assert_eq!(n["coordinator_identity"], before["coordinator_identity"]);
    assert_eq!(
        w.checkpoint().1.coordinator.coordinator_ieee.external(),
        before["coordinator_identity"]["coordinator_ieee"]
            .as_str()
            .unwrap()
    );
    w.switch_works().await;
    // The address went into the rewritable restored-EUI64 stack token: moving back clears it,
    // so the backup radio answers with its own address again.
    w.restart_main().await;
    w.until(Wait::from_secs(90), "main radio stopped", |n| {
        n["on_backup"]["main_radio"] == "stopped"
    })
    .await;
    let stop = w.network_action("network.stop").await;
    assert_eq!(stop["status"], "succeeded", "{stop}");
    let back = w.network_action("network.move_back").await;
    assert_eq!(back["status"], "succeeded", "{back}");
    assert_eq!(back["result"]["backup_address_released"], true, "{back}");
    let own = inspect(w.backup_port).await;
    assert_eq!(own.ieee.external(), format!("0x{OTHER_ADDRESS}"));
    assert!(own.blank);
    drop(w);

    // A token read that never answers leaves the takeover open: the switch fails and is
    // retried, and neither the one-time manufacturing token nor any network is written.
    let mut w = World::start(
        &["--ieee", OTHER_ADDRESS, "--silent-restored-eui"],
        "backup_takes_address=true\n",
    )
    .await;
    w.snapshot().await;
    w.stop_main();
    let n = w
        .until(Wait::from_secs(90), "uncertain takeover", |n| {
            n["diagnostic"] == "backup_switch_failed"
        })
        .await;
    assert!(
        n["error"]
            .as_str()
            .is_some_and(|e| e.contains("did not answer")),
        "{n}"
    );
    assert!(n["on_backup"].is_null());
    assert!(w.audit().is_empty(), "{:?}", w.audit());
    drop(w);

    // Firmware without the token interface falls back to the one-time manufacturing token.
    let mut w = World::start(
        &["--ieee", OTHER_ADDRESS, "--no-restored-eui"],
        "backup_takes_address=true\n",
    )
    .await;
    let before = w.network().await;
    w.snapshot().await;
    let n = w.fail_over().await;
    assert_eq!(n["on_backup"]["address"], "taken_over");
    assert_eq!(
        w.checkpoint().1.coordinator.coordinator_ieee.external(),
        before["coordinator_identity"]["coordinator_ieee"]
            .as_str()
            .unwrap()
    );
    w.switch_works().await;
    assert!(w.audit().contains(&"000c".to_owned()), "{:?}", w.audit());
}

/// Without a snapshot, or with a backup radio holding another network, nothing is written and
/// the network reports why; Start then tries the main radio again.
#[tokio::test]
async fn ember_failover_refusals_leave_the_backup_untouched() {
    let mut w = World::start(&[], "").await;
    w.fail_over_expecting("No snapshot").await;
    assert!(w.audit().is_empty(), "{:?}", w.audit());
    w.restart_main().await;
    let start = w.network_action("network.start").await;
    assert_eq!(start["status"], "succeeded", "{start}");
    drop(w);

    let mut w = World::start(&["--restore-mode", "occupied"], "").await;
    w.snapshot().await;
    w.fail_over_expecting("different Zigbee network").await;
    assert!(w.audit().is_empty(), "{:?}", w.audit());
}
impl World {
    async fn fail_over_expecting(&mut self, reason: &str) {
        self.stop_main();
        let n = self
            .until(Wait::from_secs(90), "failed switch", |n| {
                n["diagnostic"] == "backup_switch_failed"
            })
            .await;
        assert_eq!(n["state"], "disconnected");
        assert!(n["on_backup"].is_null());
        assert_eq!(n["coordinator_id"], MAIN);
        assert!(
            n["error"].as_str().is_some_and(|e| e.contains(reason)),
            "{n}"
        );
        let op = self.failover_operation().await;
        assert_eq!(op["status"], "failed", "{op}");
    }
}

/// Backup radio settings are validated with the configuration.
#[test]
fn backup_coordinator_settings_validate() {
    let registry = format!(
        "schema_version=1\ndata_dir=\"/tmp/zeesm-failover\"\n[[coordinators]]\nid=\"{MAIN}\"\nname=\"Main\"\nbackend=\"ember\"\ntransport=\"tcp:127.0.0.1:1\"\n[[coordinators]]\nid=\"{BACKUP}\"\nname=\"Backup\"\nbackend=\"ember\"\ntransport=\"tcp:127.0.0.1:2\"\n[[coordinators]]\nid=\"3c8e4a6b-9d5f-4a7c-8ebd-2f3a4b5c6d7e\"\nname=\"Other\"\nbackend=\"znp\"\ntransport=\"tcp:127.0.0.1:3\"\n"
    );
    let network = |extra: &str| {
        format!(
            "{registry}[[networks]]\nid=\"{NETWORK}\"\nname=\"n\"\ncoordinator_id=\"{MAIN}\"\nmode=\"attach\"\n{extra}"
        )
    };
    for (extra, ok) in [
        ("", true),
        (
            &format!("backup_coordinator_id=\"{BACKUP}\"\n") as &str,
            true,
        ),
        (
            &format!("backup_coordinator_id=\"{BACKUP}\"\nbackup_takes_address=true\n"),
            true,
        ),
        (
            &format!("backup_coordinator_id=\"{BACKUP}\"\nreconnect=false\n"),
            true,
        ),
        (&format!("backup_coordinator_id=\"{MAIN}\"\n"), false),
        (
            &format!("backup_coordinator_id=\"{BACKUP}\"\nreconnect_limit_seconds=0\n"),
            false,
        ),
        (
            "backup_coordinator_id=\"3c8e4a6b-9d5f-4a7c-8ebd-2f3a4b5c6d7e\"\n",
            false,
        ),
        (
            "backup_coordinator_id=\"4d9f5b7c-ae6a-4b8d-9fce-3a4b5c6d7e8f\"\n",
            false,
        ),
        ("backup_takes_address=true\n", false),
    ] {
        let parsed = zeesm::configuration::parse(&network(extra));
        assert_eq!(
            parsed.is_ok(),
            ok,
            "{extra}: {:?}",
            parsed.err().map(|e| e.message)
        );
    }
    // A radio assigned to another network cannot be a backup.
    let taken = format!(
        "{}[[networks]]\nid=\"9e1f7a3b-4c5d-4e6f-8a9b-0c1d2e3f4a5b\"\nname=\"m\"\ncoordinator_id=\"{BACKUP}\"\nmode=\"attach\"\n",
        network(&format!("backup_coordinator_id=\"{BACKUP}\"\n"))
    );
    assert!(zeesm::configuration::parse(&taken).is_err());
    // Unset settings are omitted, so existing configuration fingerprints do not change.
    let saved: zeesm::config::Config = toml::from_str(&network("")).unwrap();
    let text = toml::to_string(&saved).unwrap();
    assert!(!text.contains("backup_"), "{text}");
}

/// `network/move_back` over MQTT runs under the `[backup].mqtt_recovery` opt-in.
#[cfg(feature = "mqtt")]
#[tokio::test]
async fn mqtt_move_back_runs_under_the_recovery_opt_in() {
    use rumqttc::{AsyncClient, Event, Incoming, MqttOptions, QoS};
    let port = ports::allocate();
    let _broker = Process(
        Command::new("mosquitto")
            .args(["-p", &port.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("Mosquitto required"),
    );
    let mut w = World::start(&[], "").await;
    let config = std::fs::read_to_string(&w.config).unwrap().replace(
        "[backup]\nautomatic_refresh=false\n",
        "[backup]\nautomatic_refresh=false\nmqtt_recovery=true\n",
    );
    std::fs::write(
        &w.config,
        format!("{config}\n[mqtt]\nenabled=true\nbroker=\"127.0.0.1:{port}\"\n"),
    )
    .unwrap();
    w.restart_daemon().await;
    w.until(Wait::from_secs(40), "network ready", |n| {
        n["state"] == "ready"
    })
    .await;
    w.snapshot().await;
    w.fail_over().await;
    w.restart_main().await;
    w.until(Wait::from_secs(90), "main radio stopped", |n| {
        n["on_backup"]["main_radio"] == "stopped"
    })
    .await;
    let stop = w.network_action("network.stop").await;
    assert_eq!(stop["status"], "succeeded", "{stop}");

    let mut options = MqttOptions::new(format!("move-back-{}", Uuid::new_v4()), "127.0.0.1", port);
    options.set_keep_alive(Wait::from_secs(10));
    let (client, mut events) = AsyncClient::new(options, 16);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<rumqttc::Publish>(64);
    let task = tokio::spawn(async move {
        loop {
            match events.poll().await {
                Ok(Event::Incoming(Incoming::Publish(p))) => {
                    if tx.send(p).await.is_err() {
                        break;
                    }
                }
                Ok(_) => {}
                Err(_) => tokio::time::sleep(Wait::from_millis(50)).await,
            }
        }
    });
    let base = format!("zeesm/{NETWORK}");
    client
        .subscribe(format!("{base}/bridge/response/#"), QoS::AtLeastOnce)
        .await
        .unwrap();
    tokio::time::sleep(Wait::from_millis(200)).await;
    client
        .publish(
            format!("{base}/bridge/request/network/move_back"),
            QoS::AtLeastOnce,
            false,
            json!({"transaction":"back"}).to_string(),
        )
        .await
        .unwrap();
    let reply = tokio::time::timeout(Wait::from_secs(180), async {
        loop {
            let p = rx.recv().await.unwrap();
            if p.topic == format!("{base}/bridge/response/network/move_back") {
                break serde_json::from_slice::<Value>(&p.payload).unwrap();
            }
        }
    })
    .await
    .expect("no move_back response");
    task.abort();
    assert_eq!(reply["status"], "ok", "{reply}");
    assert_eq!(reply["transaction"], "back");
    let operations = w.get("/api/v1/operations?limit=250").await;
    let op = operations["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["action"] == "network.move_back")
        .unwrap()
        .clone();
    assert_eq!(op["status"], "succeeded", "{op}");
    let n = w.network().await;
    assert!(n["on_backup"].is_null(), "{n}");
    assert_eq!(n["coordinator_id"], MAIN);
}
