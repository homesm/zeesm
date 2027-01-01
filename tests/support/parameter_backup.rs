//! Daemon E2E for coordinator backup and restore on radios whose network lives in protocol
//! parameters (deCONZ, ESPZB): a stopped network's checkpoint restores a replaced radio by
//! request and by itself at Start, moves to a radio with another address only when named, and
//! an open-format export imports onto a blank radio of the same type. The parent test binary
//! supplies `ports` and `BACKUP` (a [`Spec`]).
use super::{BACKUP, ports};
use serde_json::{Value, json};
use std::{
    process::{Child, Command, Stdio},
    time::Duration,
};
use uuid::Uuid;

/// The radio fixture of one backend. Each test binary constructs only its own variant.
#[allow(dead_code)]
pub enum Radio {
    /// The deCONZ emulator binary.
    Deconz(&'static str),
    /// The pinned independent ESPZB simulator (`ESPZB_REFERENCE`, Node 22.18+).
    Espzb,
}
pub struct Spec {
    pub backend: &'static str,
    pub radio: Radio,
    /// The fixture's own radio address and another one, most significant byte first.
    pub ieee: &'static str,
    pub other_ieee: &'static str,
}
const NETWORK: &str = "4b5e1f0c-6d2a-4c1b-9e8f-7a6b5c4d3e2f";
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
/// One radio fixture on a fixed port, replaceable by another on the same port.
struct Fixture {
    port: u16,
    /// The ESPZB simulator's control server.
    control: Option<u16>,
    _process: Process,
    _state: tempfile::TempDir,
}
impl Fixture {
    /// A radio on `port`: blank or holding the fixture's own network, with `ieee` as its
    /// address; `extra` are further deCONZ emulator arguments, or the ESPZB launcher's extra mode
    /// and its output file.
    async fn start(port: u16, blank: bool, ieee: &str, extra: &[&str]) -> Self {
        let state = tempfile::tempdir().unwrap();
        let ready = state.path().join("ready");
        let control = matches!(BACKUP.radio, Radio::Espzb).then(ports::allocate);
        let process = match &BACKUP.radio {
            Radio::Deconz(binary) => {
                let mut command = Command::new(binary);
                command.args([
                    "--listen",
                    &format!("127.0.0.1:{port}"),
                    "--ieee",
                    ieee,
                    "--ready-file",
                ]);
                command.arg(&ready).args(extra);
                if blank {
                    command.arg("--blank");
                }
                command.stdout(Stdio::null()).stderr(Stdio::inherit());
                command.spawn().unwrap()
            }
            Radio::Espzb => {
                let (extras, output) = match extra {
                    [] => ("plain", None),
                    [mode, output] => (*mode, Some(output)),
                    _ => panic!("the ESPZB launcher takes an extra mode and its output file"),
                };
                assert!(
                    std::env::var_os("ESPZB_REFERENCE").is_some(),
                    "Set ESPZB_REFERENCE to the pinned external NCP repository"
                );
                let ncp = state.path().join("ncp");
                std::fs::create_dir(&ncp).unwrap();
                Command::new("node")
                    .arg("tests/fixtures/espzb-server.mjs")
                    .args([port.to_string(), control.unwrap().to_string()])
                    .arg(&ready)
                    .arg(&ncp)
                    .arg(if blank { "blank" } else { "formed" })
                    .arg(extras)
                    .args(output)
                    .env("ESPZB_COORDINATOR_IEEE", format!("0x{ieee}"))
                    .stdout(Stdio::null())
                    .stderr(Stdio::inherit())
                    .spawn()
                    .unwrap()
            }
        };
        let process = Process(process);
        for _ in 0..600 {
            if ready.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(ready.exists(), "radio fixture did not become ready");
        Self {
            port,
            control,
            _process: process,
            _state: state,
        }
    }
    /// The ESPZB simulator's live NWK frame counter, from its control server's `/state`.
    async fn espzb_counter(&self, client: &reqwest::Client) -> u32 {
        let control = self
            .control
            .expect("only the ESPZB simulator has a control server");
        let state: Value = client
            .get(format!("http://127.0.0.1:{control}/state"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        u32::try_from(state["ncp"]["frameCounter"].as_u64().unwrap()).unwrap()
    }
    /// Erases the ESPZB simulator's NCP with its factory reset, which clears its datasets (the
    /// NWK frame counter among them) and reboots it, as a reflash leaves the radio.
    async fn espzb_factory_reset(&self, client: &reqwest::Client) {
        let control = self
            .control
            .expect("only the ESPZB simulator has a control server");
        let reset = client
            .post(format!("http://127.0.0.1:{control}/ncp/reboot"))
            .json(&json!({"factoryReset":true}))
            .send()
            .await
            .unwrap();
        assert_eq!(reset.status(), 200, "{}", reset.text().await.unwrap());
    }
    fn config(&self) -> zeesm::config::NetworkConfig {
        serde_json::from_value(
            json!({"id":NETWORK,"name":"Backup fixture","backend":BACKUP.backend,
            "transport":format!("tcp:127.0.0.1:{}",self.port),"mode":"attach"}),
        )
        .unwrap()
    }
}
struct World {
    dir: tempfile::TempDir,
    config: std::path::PathBuf,
    daemon: Option<Process>,
    radio: Option<Fixture>,
    port: u16,
    client: reqwest::Client,
    url: String,
    token: String,
    started: bool,
}
impl World {
    async fn start(blank: bool) -> Self {
        Self::start_with(blank, &[]).await
    }
    async fn start_with(blank: bool, extra: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let api = ports::allocate();
        let port = ports::allocate();
        let token = hex::encode(rand::random::<[u8; 32]>());
        let token_path = dir.path().join("token");
        std::fs::write(&token_path, &token).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let radio = Fixture::start(port, blank, BACKUP.ieee, extra).await;
        let config = dir.path().join("zeesm.toml");
        std::fs::write(&config, format!("schema_version=1\ndata_dir={:?}\n[device_setup]\nenabled=false\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:{api}\"\ntoken_file={:?}\n[[networks]]\nid=\"{NETWORK}\"\nname=\"Backup fixture\"\nbackend=\"{}\"\ntransport=\"tcp:127.0.0.1:{port}\"\nmode=\"attach\"\nautostart=false\n", dir.path().join("data").to_string_lossy(), token_path.to_string_lossy(), BACKUP.backend)).unwrap();
        let mut w = Self {
            dir,
            config,
            daemon: None,
            radio: Some(radio),
            port,
            client: reqwest::Client::builder()
                .pool_idle_timeout(Duration::from_secs(1))
                .build()
                .unwrap(),
            url: format!("http://127.0.0.1:{api}"),
            token,
            started: false,
        };
        let child =
            ports::world_daemon(&w.config, w.dir.path(), &mut w.url, &mut w.started, None).await;
        w.daemon = Some(Process(child));
        w.until(|n| n["state"] == "stopped").await;
        w
    }
    /// Replaces the radio with another on the same port, as a person swaps the adapter.
    async fn replace(&mut self, blank: bool, ieee: &str) {
        self.replace_with(blank, ieee, &[]).await;
    }
    async fn replace_with(&mut self, blank: bool, ieee: &str, extra: &[&str]) {
        self.radio.take();
        self.radio = Some(Fixture::start(self.port, blank, ieee, extra).await);
    }
    fn radio(&self) -> zeesm::config::NetworkConfig {
        self.radio.as_ref().unwrap().config()
    }
    async fn get(&self, path: &str) -> Value {
        let r = self
            .client
            .get(format!("{}/api/v1/{path}", self.url))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "{path}");
        r.json().await.unwrap()
    }
    async fn network(&self) -> Value {
        self.get(&format!("networks/{NETWORK}")).await
    }
    async fn until(&self, done: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..600 {
            if let Ok(r) = self
                .client
                .get(format!("{}/api/v1/networks/{NETWORK}", self.url))
                .bearer_auth(&self.token)
                .send()
                .await
                && let Ok(n) = r.json::<Value>().await
                && done(&n)
            {
                return n;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("network state not reached: {}", self.network().await);
    }
    async fn execute(&self, action: &str, arguments: Value) -> Value {
        let revision = self.network().await["revision"].clone();
        let body = json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),
            "target":{"kind":"network","id":NETWORK},"action":action,"arguments":arguments,"timeout_ms":60000,"expected_revision":revision});
        let r = self
            .client
            .post(format!("{}/api/v1/operations", self.url))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 202, "{}", r.text().await.unwrap());
        let receipt: Value = r.json().await.unwrap();
        for _ in 0..1600 {
            let op = self
                .get(&format!(
                    "operations/{}",
                    receipt["operation_id"].as_str().unwrap()
                ))
                .await;
            if !matches!(op["status"].as_str(), Some("queued" | "running")) {
                return op;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{action} did not finish");
    }
    /// Creates a network on the blank radio, runs it, sends pairing traffic and stops it.
    async fn create_run_and_stop(&self) -> zeesm::model::CoordinatorIdentity {
        let created = self.execute("network.create", json!({"channel":20})).await;
        assert_eq!(created["status"], "succeeded", "{created}");
        self.run_and_stop().await
    }
    async fn run_and_stop(&self) -> zeesm::model::CoordinatorIdentity {
        let started = self.execute("network.start", json!({})).await;
        assert_eq!(started["status"], "succeeded", "{started}");
        let ready = self.until(|n| n["state"] == "ready").await;
        // A pairing window goes out as secured frames, which use outgoing counters.
        let opened = self
            .execute("network.permit_join", json!({"seconds":30}))
            .await;
        assert_eq!(opened["status"], "succeeded", "{opened}");
        let stopped = self.execute("network.stop", json!({})).await;
        assert_eq!(stopped["status"], "succeeded", "{stopped}");
        assert_eq!(
            stopped["result"]["checkpoint_refresh"], "saved",
            "{stopped}"
        );
        serde_json::from_value(ready["coordinator_identity"].clone()).unwrap()
    }
}
async fn capture(
    config: &zeesm::config::NetworkConfig,
    identity: &zeesm::model::CoordinatorIdentity,
) -> zeesm::coordinator_backup::Backup {
    zeesm::backup_radio::capture(
        config,
        identity,
        tokio::time::Instant::now() + Duration::from_secs(40),
    )
    .await
    .unwrap()
    .0
}
async fn inspect(config: &zeesm::config::NetworkConfig) -> zeesm::backup_radio::Inspection {
    zeesm::backup_radio::inspect(
        config,
        tokio::time::Instant::now() + Duration::from_secs(40),
    )
    .await
    .unwrap()
}

/// A stopped network's radio is off the air with its checkpoint; Start brings it back; a
/// replaced, blank radio of the same address takes the checkpoint by request and, under the
/// default `restore_blank` policy, by itself at Start, with every outgoing counter at or above
/// the stopped capture.
pub async fn stop_checkpoint_restores_a_replaced_coordinator() {
    let mut w = World::start(true).await;
    let identity = w.create_run_and_stop().await;
    let network = w.network().await;
    assert_eq!(network["security"]["network_key_sequence"], 0, "{network}");
    // Start resumes the network the stopped capture took off the air.
    assert_eq!(w.run_and_stop().await, identity);
    let before = capture(&w.radio(), &identity).await;
    assert!(before.devices.is_empty());
    assert_eq!(before.channel_mask, vec![20]);

    w.replace(true, BACKUP.ieee).await;
    assert!(inspect(&w.radio()).await.identity.is_none());
    let recovered = w.execute("network.recover", json!({})).await;
    assert_eq!(recovered["status"], "succeeded", "{recovered}");
    let after = capture(&w.radio(), &identity).await;
    assert!(zeesm::backup_radio::restored_matches(&before, &after));
    assert!(after.network_key.frame_counter >= before.network_key.frame_counter);
    assert!(after.network_key.key.same(&before.network_key.key));
    let started = w.execute("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let restored = w.until(|n| n["state"] == "ready").await;
    assert_eq!(restored["channel"], 20);
    assert_eq!(
        serde_json::from_value::<zeesm::model::CoordinatorIdentity>(
            restored["coordinator_identity"].clone()
        )
        .unwrap(),
        identity
    );

    // The default restore_blank policy restores a second replacement at Start by itself.
    let stopped = w.execute("network.stop", json!({})).await;
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
    let saved = capture(&w.radio(), &identity).await;
    w.replace(true, BACKUP.ieee).await;
    let automatic = w.execute("network.start", json!({})).await;
    assert_eq!(automatic["status"], "succeeded", "{automatic}");
    w.until(|n| n["state"] == "ready").await;
    let stopped = w.execute("network.stop", json!({})).await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    let again = capture(&w.radio(), &identity).await;
    assert!(zeesm::backup_radio::restored_matches(&saved, &again));
    assert!(again.network_key.frame_counter >= saved.network_key.frame_counter);
}

/// deCONZ firmware without the frame counter parameter neither gives a checkpoint nor takes one:
/// its Stop capture fails (the network still starts again), and a blank one is refused before
/// anything is written. Only the deCONZ binary runs it: its emulator models that firmware.
#[allow(dead_code)]
pub async fn firmware_without_frame_counter_neither_backs_up_nor_restores() {
    assert!(matches!(BACKUP.radio, Radio::Deconz(_)));
    let w = World::start_with(false, &["--no-frame-counter"]).await;
    let started = w.execute("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.until(|n| n["state"] == "ready").await;
    let stopped = w.execute("network.stop", json!({})).await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "capture_failed",
        "{stopped}"
    );
    let again = w.execute("network.start", json!({})).await;
    assert_eq!(again["status"], "succeeded", "{again}");
    w.until(|n| n["state"] == "ready").await;
    let stopped = w.execute("network.stop", json!({})).await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");

    drop(w);
    // A good radio's checkpoint is refused by a blank one without the parameter.
    let mut w = World::start(true).await;
    w.create_run_and_stop().await;
    w.replace_with(true, BACKUP.ieee, &["--no-frame-counter"])
        .await;
    let refused = w.execute("network.recover", json!({})).await;
    assert_eq!(
        refused["error"]["code"], "restore_incompatible",
        "{refused}"
    );
    assert!(inspect(&w.radio()).await.identity.is_none());
}

/// The NWK counters each run of the fixture's network used, as its counter log records them:
/// from (inclusive) and to (exclusive). The deCONZ emulator logs a run when the network connects,
/// the ESPZB launcher when the NCP reboots or leaves the network.
fn used_counters(log: &std::path::Path) -> Vec<(u32, u32)> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let values: Vec<u32> = line.split(' ').map(|v| v.parse().unwrap()).collect();
            (values[0], values[1])
        })
        .collect()
}
/// What the pinned intent of the network's unfinished restore records about its attempts.
fn recorded_attempts(w: &World) -> Value {
    let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    let metadata: String = db
        .query_row("SELECT metadata FROM coordinator_restores", [], |r| {
            r.get(0)
        })
        .unwrap();
    serde_json::from_str::<Value>(&metadata).unwrap()["attempts"].clone()
}

/// A restore whose write connected the network and then failed its readback has sent frames
/// under the network key; its readback took the network offline and read the counter, which
/// the pinned intent records as measured. Once the radio is erased, the retry of the
/// unfinished restore starts above every counter that attempt used, where a retry from the
/// checkpoint's counter would use them again. The deCONZ emulator and the ESPZB launcher model
/// the failed readback.
pub async fn failed_readback_retry_starts_above_the_counters_it_used() {
    let mut w = World::start(true).await;
    let identity = w.create_run_and_stop().await;
    // The least counter the checkpoint holds. A deCONZ capture of the stopped radio is the
    // checkpoint's own counter. An ESPZB capture adds the milliseconds of its own reboot window,
    // so the checkpoint exceeds the stopped radio's live counter by the margin and at least one
    // millisecond.
    let checkpoint = match BACKUP.radio {
        Radio::Deconz(_) => {
            capture(&w.radio(), &identity)
                .await
                .network_key
                .frame_counter
        }
        Radio::Espzb => {
            w.radio.as_ref().unwrap().espzb_counter(&w.client).await
                + zeesm::coordinator_import::ESPZB_COUNTER_MARGIN
                + 1
        }
    };
    let log = w.dir.path().join("counters");
    let log_arg = log.to_str().unwrap();
    // Each run of the network sends frames, and the first readback after the restore's write
    // finds a wrong network key.
    let faults = match BACKUP.radio {
        Radio::Deconz(_) => vec![
            "--traffic",
            "3000",
            "--readback-faults",
            "1",
            "--counter-log",
            log_arg,
        ],
        Radio::Espzb => vec!["readback-fault", log_arg],
    };
    w.replace_with(true, BACKUP.ieee, &faults).await;
    let failed = w.execute("network.recover", json!({})).await;
    assert_eq!(failed["status"], "unknown", "{failed}");
    assert_eq!(failed["error"]["code"], "restore_unresolved", "{failed}");
    assert_eq!(
        failed["error"]["cause"], "coordinator_restore_uncertain",
        "{failed}"
    );
    let first = used_counters(&log);
    assert_eq!(first.len(), 1, "{first:?}");
    let (from, end) = first[0];
    // The attempt wrote the checkpoint's counter and sent frames from it.
    assert!(
        from >= checkpoint && end > from,
        "{first:?} for the checkpoint's {checkpoint}"
    );
    // Measured by the readback once the radio stopped: no running attempt is left to add time
    // for, and the record lies at or above the end of what the attempt used.
    let attempts = recorded_attempts(&w);
    assert!(attempts["running_since"].is_null(), "{attempts}");
    assert!(
        attempts["counters"]["network"].as_u64().unwrap() >= u64::from(end),
        "{attempts} {first:?}"
    );
    // The radio is erased, as another application or a reflash leaves it.
    match BACKUP.radio {
        Radio::Deconz(_) => {
            #[cfg(feature = "radio-deconz")]
            {
                let mut session = zeesm::backends::deconz_formation::Session::open(
                    &w.radio(),
                    tokio::time::Instant::now() + Duration::from_secs(40),
                )
                .await
                .unwrap();
                session.erase().await.unwrap();
            }
            #[cfg(not(feature = "radio-deconz"))]
            unreachable!("the deCONZ emulator runs only with the radio-deconz feature");
        }
        Radio::Espzb => {
            w.radio
                .as_ref()
                .unwrap()
                .espzb_factory_reset(&w.client)
                .await
        }
    }
    let retried = w.execute("network.recover", json!({})).await;
    assert_eq!(retried["status"], "succeeded", "{retried}");
    let retry = used_counters(&log)[1..].to_vec();
    assert_eq!(retry.len(), 1, "{retry:?}");
    assert!(
        retry[0].0 >= end,
        "the retry used a counter the failed attempt used: {retry:?} after {first:?}"
    );
    let started = w.execute("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.until(|n| n["state"] == "ready").await;
}

/// A blank radio with another address takes the network only when the request names it, and
/// then answers with the network's coordinator address.
pub async fn another_address_takes_the_network_only_when_named() {
    let mut w = World::start(true).await;
    let identity = w.create_run_and_stop().await;
    w.replace(true, BACKUP.other_ieee).await;
    let refused = w.execute("network.start", json!({})).await;
    assert_eq!(refused["error"]["code"], "blank_radio", "{refused}");
    assert_eq!(
        refused["error"]["details"]["checkpoint"]["confirmation"], "radio_changed",
        "{refused}"
    );
    let unnamed = w.execute("network.recover", json!({})).await;
    assert_eq!(unnamed["error"]["code"], "radio_changed", "{unnamed}");
    // Nothing was written: the radio keeps its own address.
    let untouched = inspect(&w.radio()).await;
    assert_eq!(
        untouched.coordinator_ieee,
        format!("0x{}", BACKUP.other_ieee)
    );
    assert!(untouched.identity.is_none());
    let moved = w
        .execute(
            "network.recover",
            json!({"adopt_radio":format!("0x{}", BACKUP.other_ieee)}),
        )
        .await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    assert_eq!(moved["result"]["address_written"], true, "{moved}");
    let found = inspect(&w.radio()).await;
    assert_eq!(found.coordinator_ieee, identity.coordinator_ieee);
    assert_eq!(found.identity.as_ref(), Some(&identity));
    let started = w.execute("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.until(|n| n["state"] == "ready").await;
}

/// An open-format export of the network imports onto a blank radio of the same type in another
/// gateway, with the export's counters, and the network starts there.
pub async fn open_export_imports_onto_a_blank_radio_of_the_same_type() {
    let w = World::start(true).await;
    let identity = w.create_run_and_stop().await;
    let captured = capture(&w.radio(), &identity).await;
    let key = zeesm::backup_archive::generate_identity();
    let exported = w
        .execute(
            "network.backup.export",
            json!({"recipients":[key.to_public().to_string()],"format":"open_coordinator_backup"}),
        )
        .await;
    assert_eq!(exported["status"], "succeeded", "{exported}");
    let artifact = exported["result"]["artifact"]["artifact_id"]
        .as_str()
        .unwrap();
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
    let mut plain = vec![];
    {
        use std::io::Read;
        age::Decryptor::new(&encrypted[..])
            .unwrap()
            .decrypt(std::iter::once(&key as &dyn age::Identity))
            .unwrap()
            .read_to_end(&mut plain)
            .unwrap();
    }
    let imported = zeesm::coordinator_import::Imported::from_bytes(&plain).unwrap();
    assert_eq!(imported.backup.identity(), identity);
    // The export bounds every counter the stopped source used. A deCONZ capture is the radio's
    // reading plus a fixed margin, so any capture of the stopped radio is that bound. An ESPZB
    // capture adds the milliseconds of its own reboot window, so two captures' bounds are not
    // ordered; the export must exceed the radio's live counter by the margin, at least one
    // millisecond of window and the checkpoint's one.
    let used = match BACKUP.radio {
        Radio::Deconz(_) => captured.network_key.frame_counter,
        Radio::Espzb => {
            w.radio.as_ref().unwrap().espzb_counter(&w.client).await
                + zeesm::coordinator_import::ESPZB_COUNTER_MARGIN
                + 1
        }
    };
    assert!(
        imported.backup.network_key.frame_counter > used,
        "{} <= {used}",
        imported.backup.network_key.frame_counter
    );
    drop(w);

    let v = World::start(true).await;
    let digest = {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(&plain))
    };
    let staged = v
        .client
        .post(format!("{}/api/v1/artifacts", v.url))
        .bearer_auth(&v.token)
        .header("Content-Type", "application/octet-stream")
        .header("X-Zeesm-Artifact-Kind", "backup_import")
        .header("X-Zeesm-Artifact-Length", plain.len().to_string())
        .header("X-Zeesm-Artifact-Sha256", digest)
        .body(plain)
        .send()
        .await
        .unwrap();
    assert_eq!(staged.status(), 201, "{}", staged.text().await.unwrap());
    let staged: Value = staged.json().await.unwrap();
    let done = v
        .execute(
            "backup.import_coordinator",
            json!({"artifact_id":staged["artifact_id"],"source_retired":true}),
        )
        .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(done["result"]["preflight"]["writes_radio"], true, "{done}");
    let after = capture(&v.radio(), &identity).await;
    assert!(after.network_key.key.same(&captured.network_key.key));
    assert!(after.network_key.frame_counter >= imported.backup.network_key.frame_counter);
    let started = v.execute("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    v.until(|n| n["state"] == "ready").await;
}
