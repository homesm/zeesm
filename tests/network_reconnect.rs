//! Automatic reconnection after a lost coordinator link. A local TCP relay between the
//! daemon and the coordinator emulator cuts and restores the link; while cut it accepts and
//! closes each connection, counting reconnection attempts.
#![cfg(any(feature = "radio-znp", feature = "radio-ezsp"))]
use chrono::{Duration, Utc};
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration as Wait, Instant},
};
use tempfile::TempDir;
use uuid::Uuid;

const NETWORK: &str = "5c1f3a9e-8a51-4d6e-9f43-2b7d61c0a8e4";
#[path = "support/ports.rs"]
mod ports;

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
#[derive(Default)]
struct LinkState {
    cut: bool,
    attempts: usize,
    connections: usize,
    relays: Vec<tokio::task::JoinHandle<()>>,
}
/// The coordinator's network link as seen by the daemon.
#[derive(Clone, Default)]
struct Link(Arc<Mutex<LinkState>>);
impl Link {
    /// Relay on a port the kernel picks, returned with the link.
    async fn start(radio: u16) -> (Self, u16, tokio::task::JoinHandle<()>) {
        let link = Self::default();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let listen = listener.local_addr().unwrap().port();
        let state = link.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut inbound, _)) = listener.accept().await else {
                    return;
                };
                let mut s = state.0.lock().unwrap();
                s.connections += 1;
                if s.cut {
                    s.attempts += 1;
                    drop(inbound);
                    continue;
                }
                s.relays.push(tokio::spawn(async move {
                    if let Ok(mut outbound) =
                        tokio::net::TcpStream::connect(("127.0.0.1", radio)).await
                    {
                        let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                    }
                }));
            }
        });
        (link, listen, task)
    }
    /// Close the open connection and refuse every new one until restored.
    fn cut(&self) {
        let mut s = self.0.lock().unwrap();
        s.cut = true;
        s.attempts = 0;
        for relay in s.relays.drain(..) {
            relay.abort();
        }
    }
    fn restore(&self) {
        self.0.lock().unwrap().cut = false;
    }
    fn attempts(&self) -> usize {
        self.0.lock().unwrap().attempts
    }
    /// Every connection the daemon opened, cut or not.
    fn connections(&self) -> usize {
        self.0.lock().unwrap().connections
    }
}
struct World {
    _dir: TempDir,
    _daemon: Process,
    radio: Process,
    radio_port: u16,
    emulator: &'static str,
    extra: &'static [&'static str],
    link: Link,
    _relay: tokio::task::JoinHandle<()>,
    client: Client,
    url: String,
    token: String,
}
fn emulator(path: &str, port: u16, extra: &[&str]) -> Process {
    Process(
        Command::new(path)
            .args(["--listen", &format!("127.0.0.1:{port}"), "--fragment"])
            .args(extra)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    )
}
impl World {
    async fn start(backend: &str, emulator_path: &'static str, policy: &str) -> Self {
        Self::start_with(backend, emulator_path, policy, &[]).await
    }
    async fn start_with(
        backend: &str,
        emulator_path: &'static str,
        policy: &str,
        extra: &'static [&'static str],
    ) -> Self {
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
        let config: PathBuf = dir.path().join("zeesm.toml");
        let mut command = Command::new(emulator_path);
        command
            .arg("--fragment")
            .args(extra)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        let name = std::path::Path::new(emulator_path)
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let (radio, radio_port) = ports::listen(&mut command, &name).await;
        let radio = Process(radio);
        let (link, relay, relay_task) = Link::start(radio_port).await;
        std::fs::write(&config, format!("schema_version=1\ndata_dir={:?}\n[backup]\nautomatic_refresh=false\n[device_setup]\nenabled=false\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:{api}\"\ntoken_file={:?}\n[[networks]]\nid=\"{NETWORK}\"\nname=\"Reconnect fixture\"\nbackend=\"{backend}\"\ntransport=\"tcp:127.0.0.1:{relay}\"\nmode=\"attach\"\n{policy}", dir.path().join("data").to_string_lossy(), token_path.to_string_lossy())).unwrap();
        let (mut url, mut started) = (format!("http://127.0.0.1:{api}"), false);
        // Slow attempts every 12 seconds instead of 5 minutes: still slower than the
        // 5-second quick schedule the limit ends, so the change of pace is observable.
        let daemon = Process(
            ports::world_daemon_with(
                &config,
                dir.path(),
                &mut url,
                &mut started,
                None,
                &[("ZEESM_TEST_SLOW_RECONNECT_SECONDS", "12")],
            )
            .await,
        );
        let w = Self {
            _dir: dir,
            _daemon: daemon,
            radio,
            radio_port,
            emulator: emulator_path,
            extra,
            link,
            _relay: relay_task,
            client: Client::builder()
                .pool_idle_timeout(Wait::from_secs(1))
                .build()
                .unwrap(),
            url,
            token,
        };
        w.until(Wait::from_secs(40), "network ready with devices", |n| {
            n["state"] == "ready"
        })
        .await;
        for _ in 0..300 {
            if w.try_get("/api/v1/resources")
                .await
                .is_some_and(|v| output(&v).is_some())
            {
                return w;
            }
            tokio::time::sleep(Wait::from_millis(200)).await;
        }
        panic!("fixture devices were not discovered");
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
            assert!(matches!(status, 409 | 429 | 503), "{status}: {value}");
            tokio::time::sleep(Wait::from_millis(200)).await;
        }
        panic!("request was not admitted: {body}");
    }
    async fn complete(&self, id: &str) -> Value {
        for _ in 0..300 {
            let op = self.get(&format!("/api/v1/operations/{id}")).await;
            if !["queued", "running"].contains(&op["status"].as_str().unwrap()) {
                return op;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        panic!("operation {id} did not finish");
    }
    async fn lifecycle(&self, action: &str) -> Value {
        let revision = self.network().await["revision"].clone();
        let op = self
            .submit(&json!({"target":{"kind":"network","id":NETWORK},"action":action,"arguments":{},"timeout_ms":30000,"expected_revision":revision}))
            .await;
        assert_eq!(op["status"], "succeeded", "{op}");
        op
    }
    /// Save this network's reconnection policy through the shared configuration operation.
    async fn policy(&self, reconnect: bool, limit: u32) {
        let current = self.get("/api/v1/configuration").await;
        let mut config: zeesm::config::Config =
            toml::from_str(current["document"].as_str().unwrap()).unwrap();
        let network = &mut config.networks[0];
        network.reconnect = reconnect;
        network.reconnect_limit_seconds = limit;
        let op = self
            .submit(&json!({"target":{"kind":"service","id":"daemon"},"action":"configuration.network.set","arguments":{"network":network},"timeout_ms":30000,"expected_revision":current["revision"]}))
            .await;
        assert_eq!(op["status"], "succeeded", "{op}");
        let n = self.network().await;
        assert_eq!(n["reconnect"], reconnect);
        assert_eq!(n["reconnect_limit_seconds"], limit);
    }
    /// Switch the fixture device on and off. Right after a reconnection the driver may not have
    /// heard the device yet and refuses the command before sending it (`device_not_ready`, "retry
    /// once it has been heard"); such a refusal is retried for at most 20 seconds.
    async fn switch_works(&self) {
        let resources = self.get("/api/v1/resources").await;
        let component = output(&resources).expect("switchable fixture device");
        for on in [true, false] {
            let deadline = Instant::now() + Wait::from_secs(20);
            let op = loop {
                let op = self
                    .submit(&json!({"target":{"kind":"component","id":component},"action":"switch.set","arguments":{"on":on},"timeout_ms":5000}))
                    .await;
                if op["error"]["code"] != "device_not_ready" || Instant::now() >= deadline {
                    break op;
                }
                tokio::time::sleep(Wait::from_millis(200)).await;
            };
            assert_eq!(op["status"], "succeeded", "{op}");
        }
    }
    fn restart_radio(&mut self) {
        let _ = self.radio.0.kill();
        let _ = self.radio.0.wait();
        self.radio = emulator(self.emulator, self.radio_port, self.extra);
    }
}
/// The first switchable component of any discovered device; device order is not fixed.
fn output(resources: &Value) -> Option<String> {
    resources["items"]
        .as_array()?
        .iter()
        .flat_map(|r| r["components"].as_array().into_iter().flatten())
        .find(|c| c["key"] == "output")
        .and_then(|c| c["id"].as_str())
        .map(str::to_owned)
}
fn reconnecting(n: &Value) -> bool {
    n["reconnect_status"]["status"] == "reconnecting"
}
fn gave_up(n: &Value) -> bool {
    n["reconnect_status"]["status"] == "gave_up"
}
fn slow(n: &Value) -> bool {
    n["reconnect_status"]["status"] == "retrying_slowly"
}

/// Drop the link for eight seconds, optionally restarting the radio meanwhile, and check
/// the paced attempts, the reported state and the resumed network.
async fn drop_and_restore(w: &mut World, restart_radio: bool) {
    let before = w.network().await;
    assert_eq!(before["reconnect"], true);
    assert_eq!(before["reconnect_limit_seconds"], 600);
    assert!(before["reconnect_status"].is_null());
    let cut = Instant::now();
    w.link.cut();
    let lost = w
        .until(Wait::from_secs(10), "reconnecting state", reconnecting)
        .await;
    assert_eq!(lost["state"], "disconnected");
    assert_eq!(lost["desired_state"], "running");
    assert!(lost["reconnect_status"]["next_attempt_at"].is_string());
    assert!(lost["reconnect_status"]["give_up_at"].is_string());
    if restart_radio {
        w.restart_radio();
    }
    let later = w
        .until(Wait::from_secs(10), "a later attempt", |n| {
            n["reconnect_status"]["attempt"].as_u64() >= Some(3)
        })
        .await;
    assert_eq!(
        later["reconnect_status"]["since"],
        lost["reconnect_status"]["since"]
    );
    // The shared runtime summary (also served over MQTT and MCP) carries the same state.
    let runtime = w.get("/api/v1/runtime").await;
    let summary = runtime["networks"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == NETWORK)
        .unwrap();
    assert_eq!(summary["reconnect"], true);
    assert_eq!(summary["reconnect_status"]["status"], "reconnecting");
    tokio::time::sleep(Wait::from_secs(8).saturating_sub(cut.elapsed())).await;
    // Waits of 1, 2 and 3 seconds allow at most four attempts in eight seconds; a fixed
    // one-second retry would make at least six.
    let attempts = w.link.attempts();
    assert!(
        (2..=4).contains(&attempts),
        "{attempts} attempts in 8 seconds"
    );
    let restored = Instant::now();
    w.link.restore();
    let ready = w
        .until(Wait::from_secs(30), "ready after restore", |n| {
            n["state"] == "ready"
        })
        .await;
    eprintln!(
        "link cut {:?}, reconnected {:?} after restore",
        restored - cut,
        restored.elapsed()
    );
    assert!(ready["reconnect_status"].is_null(), "{ready}");
    assert!(ready["error"].is_null());
    assert_eq!(
        ready["coordinator_identity"],
        before["coordinator_identity"]
    );
    w.switch_works().await;
}

/// Past the limit without a backup radio, keep trying slowly and resume by itself when the
/// coordinator returns; turn the switch off and on live; Stop ends retries immediately,
/// quick or slow.
async fn slow_retry_and_stop(w: &World) {
    w.policy(true, 10).await;
    let cut = Instant::now();
    w.link.cut();
    let slowed = w
        .until(Wait::from_secs(30), "slow attempts after 10 seconds", slow)
        .await;
    let elapsed = cut.elapsed();
    assert!(
        elapsed >= Wait::from_secs(10) && elapsed < Wait::from_secs(25),
        "{elapsed:?}"
    );
    assert_eq!(slowed["state"], "disconnected");
    assert_eq!(slowed["desired_state"], "running");
    assert_ne!(slowed["diagnostic"], "reconnect_stopped");
    assert!(slowed["reconnect_status"]["attempt"].as_u64() >= Some(3));
    assert!(slowed["reconnect_status"]["give_up_at"].is_null());
    // Slow pace: at most one more attempt in 13 seconds (the quick schedule makes two).
    let attempts = w.link.attempts();
    tokio::time::sleep(Wait::from_secs(13)).await;
    let made = w.link.attempts() - attempts;
    assert!(
        (1..=2).contains(&made),
        "{made} attempts while retrying slowly"
    );
    assert!(slow(&w.network().await));
    // The coordinator returns: the next slow attempt attaches without a Start.
    w.link.restore();
    let ready = w
        .until(Wait::from_secs(30), "ready after a slow attempt", |n| {
            n["state"] == "ready"
        })
        .await;
    assert!(ready["reconnect_status"].is_null(), "{ready}");
    w.switch_works().await;

    // Slow again, then Stop: no attempt follows it.
    w.link.cut();
    w.until(Wait::from_secs(40), "slow attempts again", slow)
        .await;
    w.lifecycle("network.stop").await;
    let n = w.network().await;
    assert_eq!(n["state"], "stopped");
    assert!(n["reconnect_status"].is_null());
    let attempts = w.link.attempts();
    tokio::time::sleep(Wait::from_secs(14)).await;
    assert_eq!(w.link.attempts(), attempts, "no attempt after Stop");
    w.link.restore();
    w.lifecycle("network.start").await;

    // Off: the first loss stops at once and the radio sees no retry.
    w.policy(false, 10).await;
    w.link.cut();
    let off = w
        .until(Wait::from_secs(10), "immediate give-up when off", gave_up)
        .await;
    assert_eq!(off["reconnect_status"]["attempt"], 1);
    tokio::time::sleep(Wait::from_secs(4)).await;
    assert_eq!(w.link.attempts(), 0);
    w.link.restore();
    w.lifecycle("network.start").await;

    // Keep trying, then Stop: Stop wins and no attempt follows it.
    w.policy(true, 0).await;
    w.link.cut();
    let trying = w
        .until(
            Wait::from_secs(10),
            "reconnecting without limit",
            reconnecting,
        )
        .await;
    assert!(trying["reconnect_status"]["give_up_at"].is_null());
    w.lifecycle("network.stop").await;
    let n = w.network().await;
    assert_eq!(n["state"], "stopped");
    assert!(n["reconnect_status"].is_null());
    let attempts = w.link.attempts();
    tokio::time::sleep(Wait::from_secs(4)).await;
    assert_eq!(w.link.attempts(), attempts, "no attempt after Stop");
    w.link.restore();
    w.lifecycle("network.start").await;
    w.switch_works().await;
}

#[cfg(feature = "radio-znp")]
#[tokio::test]
async fn znp_reconnects_after_link_drop_and_radio_restart() {
    let mut w = World::start("znp", env!("CARGO_BIN_EXE_zeesm-znp-emulator"), "").await;
    drop_and_restore(&mut w, false).await;
    drop_and_restore(&mut w, true).await;
}
#[cfg(feature = "radio-znp")]
#[tokio::test]
async fn znp_reconnection_slows_after_its_limit_and_stop_wins() {
    let w = World::start("znp", env!("CARGO_BIN_EXE_zeesm-znp-emulator"), "").await;
    slow_retry_and_stop(&w).await;
}
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn ember_reconnects_after_link_drop_and_radio_restart() {
    let mut w = World::start("ember", env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"), "").await;
    drop_and_restore(&mut w, false).await;
    drop_and_restore(&mut w, true).await;
}
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn ember_reconnection_slows_after_its_limit_and_stop_wins() {
    let w = World::start("ember", env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"), "").await;
    slow_retry_and_stop(&w).await;
}
/// Settings saved in the configuration file round-trip and are validated.
#[test]
fn reconnect_settings_validate() {
    let base = "schema_version=1\ndata_dir=\"/tmp/zeesm-fixture\"\n[[networks]]\nid=\"5c1f3a9e-8a51-4d6e-9f43-2b7d61c0a8e4\"\nname=\"n\"\nbackend=\"emulator\"\ntransport=\"tcp:127.0.0.1:1\"\nmode=\"attach\"\n";
    for (extra, ok) in [
        ("", true),
        ("reconnect=false\n", true),
        ("reconnect_limit_seconds=0\n", true),
        ("reconnect_limit_seconds=10\n", true),
        ("reconnect_limit_seconds=86400\n", true),
        ("reconnect_limit_seconds=9\n", false),
        ("reconnect_limit_seconds=86401\n", false),
    ] {
        let parsed = zeesm::configuration::parse(&format!("{base}{extra}"));
        assert_eq!(parsed.is_ok(), ok, "{extra}");
    }
    let defaults: zeesm::config::Config = toml::from_str(base).unwrap();
    assert!(defaults.networks[0].reconnect);
    assert_eq!(defaults.networks[0].reconnect_limit_seconds, 600);
    // Defaults are omitted, so existing configuration fingerprints do not change.
    let saved = toml::to_string(&defaults).unwrap();
    assert!(!saved.contains("reconnect"), "{saved}");
}
#[test]
fn reconnect_waits_grow_to_one_minute() {
    let waits: Vec<u64> = (1..=19)
        .map(|n| zeesm::radio::reconnect_delay(n).as_secs())
        .collect();
    assert_eq!(
        waits,
        [
            1, 2, 3, 5, 5, 5, 5, 5, 5, 5, 5, 5, 10, 15, 20, 30, 45, 60, 60
        ]
    );
    // A 20-second outage is retried at about 1, 3, 6, 11, 16 and 21 seconds.
    assert_eq!(waits[..6].iter().sum::<u64>(), 21);
    assert_eq!(zeesm::radio::reconnect_delay(0).as_secs(), 1);
    assert_eq!(zeesm::radio::reconnect_delay(u32::MAX).as_secs(), 60);
}
/// More callbacks than the receiver holds arrive while Ember is still attaching: the
/// oldest are dropped as input loss and attachment completes on its first connection.
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn ember_attaches_through_a_callback_flood_without_reconnecting() {
    let w = World::start_with(
        "ember",
        env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"),
        "",
        &["--attach-reports", "120"],
    )
    .await;
    let n = w.network().await;
    assert_eq!(n["state"], "ready");
    assert!(n["reconnect_status"].is_null(), "{n}");
    assert_eq!(w.link.connections(), 1, "attachment reconnected");
    w.switch_works().await;
    tokio::time::sleep(Wait::from_secs(2)).await;
    assert_eq!(w.link.connections(), 1);
}
/// The same flood delivered slowly (120 reports 50 ms apart, about 6 seconds): the response
/// queued behind them arrives after more than 5 seconds, but frames keep coming, so the
/// request waits for it instead of failing and reconnecting.
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn ember_attaches_through_a_slow_callback_flood_without_reconnecting() {
    let w = World::start_with(
        "ember",
        env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"),
        "",
        &["--attach-reports", "120", "--attach-report-delay-ms", "50"],
    )
    .await;
    let n = w.network().await;
    assert_eq!(n["state"], "ready");
    assert!(n["reconnect_status"].is_null(), "{n}");
    assert_eq!(w.link.connections(), 1, "attachment reconnected");
}
