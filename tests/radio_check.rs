#![cfg(all(
    feature = "radio-znp",
    feature = "radio-ezsp",
    feature = "radio-deconz",
    feature = "radio-xbee"
))]
//! Radio firmware checks against the protocol emulators, a Spinel (OpenThread) radio, a silent
//! listener and a closed port.
use chrono::{Duration, Utc};
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration as Wait,
};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

#[path = "support/ports.rs"]
mod ports;

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
/// An emulator on a port it chooses and reports.
async fn emulator(binary: &str) -> (Process, u16) {
    let mut command = Command::new(binary);
    command.stdout(Stdio::null()).stderr(Stdio::inherit());
    let name = std::path::Path::new(binary)
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let (child, port) = ports::listen(&mut command, &name).await;
    (Process(child), port)
}
/// A test-side listener on a port the kernel picks.
async fn local_listener() -> (tokio::net::TcpListener, u16) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}
const THREAD_FIRMWARE: &str = "SL-OPENTHREAD/2.4.4.0_GitHub-7074a43e4; EFR32; Mar 14 2024";
const THREAD_ADDRESS: [u8; 8] = [0x28, 0x2c, 0x02, 0xff, 0xfe, 0x01, 0x02, 0x03];

/// An OpenThread radio co-processor answering Spinel property reads, written independently of
/// the daemon's client. It announces a reset first, as a radio does after power-up.
async fn thread_radio(listener: tokio::net::TcpListener) {
    fn fcs(data: &[u8]) -> u16 {
        let mut crc = 0xffffu16;
        for b in data {
            crc ^= *b as u16;
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0x8408
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn hdlc(payload: &[u8]) -> Vec<u8> {
        let mut raw = payload.to_vec();
        raw.extend(fcs(payload).to_le_bytes());
        let mut out = vec![0x7e];
        for b in raw {
            if [0x7e, 0x7d, 0x11, 0x13, 0xf8].contains(&b) {
                out.extend([0x7d, b ^ 0x20]);
            } else {
                out.push(b);
            }
        }
        out.push(0x7e);
        out
    }
    loop {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        tokio::spawn(async move {
            // LAST_STATUS = RESET_POWER_ON, unsolicited (TID 0).
            let _ = stream.write_all(&hdlc(&[0x80, 6, 0, 0x70])).await;
            let mut frame = vec![];
            let mut escaped = false;
            let mut buffer = [0u8; 256];
            loop {
                let Ok(n) = stream.read(&mut buffer).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                for &b in &buffer[..n] {
                    match b {
                        0x7e => {
                            let f = std::mem::take(&mut frame);
                            if f.len() < 5
                                || fcs(&f[..f.len() - 2]).to_le_bytes() != f[f.len() - 2..]
                            {
                                continue;
                            }
                            // Header, GET (2), one-byte property.
                            if f[1] != 2 {
                                continue;
                            }
                            let value: Vec<u8> = match f[2] {
                                1 => vec![4, 3],
                                2 => [THREAD_FIRMWARE.as_bytes(), &[0]].concat(),
                                8 => THREAD_ADDRESS.to_vec(),
                                _ => continue,
                            };
                            let reply = [&[f[0], 6, f[2]][..], &value].concat();
                            if stream.write_all(&hdlc(&reply)).await.is_err() {
                                return;
                            }
                        }
                        0x7d => escaped = true,
                        _ => {
                            frame.push(if escaped { b ^ 0x20 } else { b });
                            escaped = false;
                        }
                    }
                }
            }
        });
    }
}

struct World {
    dir: TempDir,
    config: PathBuf,
    daemon: Option<Process>,
    client: Client,
    url: String,
    token: String,
    /// The daemon has started once; only a first start may move to a fresh API port.
    started: bool,
}
impl World {
    async fn start(coordinators: &str) -> Self {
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
        let config = dir.path().join("zeesm.toml");
        std::fs::write(
            &config,
            format!(
                "schema_version=1\ndata_dir={:?}\n[device_setup]\nenabled=false\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:{api}\"\ntoken_file={:?}\n{coordinators}",
                dir.path().join("data").to_string_lossy(),
                token_path.to_string_lossy()
            ),
        )
        .unwrap();
        let mut w = Self {
            dir,
            config,
            daemon: None,
            client: Client::builder()
                .pool_idle_timeout(std::time::Duration::from_secs(1))
                .build()
                .unwrap(),
            url: format!("http://127.0.0.1:{api}"),
            token,
            started: false,
        };
        w.restart().await;
        w
    }
    async fn restart(&mut self) {
        self.daemon.take();
        let child = ports::world_daemon(
            &self.config,
            self.dir.path(),
            &mut self.url,
            &mut self.started,
            None,
        )
        .await;
        self.daemon = Some(Process(child));
        for _ in 0..200 {
            if let Ok(r) = self
                .client
                .get(format!("{}/api/v1/radio-checks", self.url))
                .bearer_auth(&self.token)
                .send()
                .await
                && r.status() == 200
            {
                return;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        panic!("daemon did not start");
    }
    async fn get(&self, path: &str) -> Value {
        let response = self
            .client
            .get(format!("{}{path}", self.url))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "{path}");
        response.json().await.unwrap()
    }
    async fn check(&self, radio: &str) -> (u16, Value) {
        let response = self
            .client
            .post(format!("{}/api/v1/radio-checks/{radio}", self.url))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap();
        (response.status().as_u16(), response.json().await.unwrap())
    }
    async fn identify(&self, body: Value) -> (u16, Value) {
        let response = self
            .client
            .post(format!(
                "{}/api/v1/configuration/coordinators/identify",
                self.url
            ))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        (response.status().as_u16(), response.json().await.unwrap())
    }
    async fn checks(&self) -> Vec<Value> {
        self.get("/api/v1/radio-checks").await["items"]
            .as_array()
            .unwrap()
            .clone()
    }
    /// Saves coordinators through the same operation the coordinator editor uses.
    async fn save(&self, coordinators: Value) {
        let current = self.get("/api/v1/configuration").await;
        let body = json!({
            "request_id": Uuid::new_v4(),
            "admit_before": (Utc::now() + Duration::seconds(30)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "target": {"kind": "service", "id": "daemon"},
            "action": "configuration.networks.set",
            "arguments": {"settings": {"networks": [], "coordinators": coordinators}},
            "expected_revision": current["revision"],
            "timeout_ms": 30000,
        });
        let response = self
            .client
            .post(format!("{}/api/v1/operations", self.url))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
        let id = response.json::<Value>().await.unwrap()["operation_id"]
            .as_str()
            .unwrap()
            .to_owned();
        for _ in 0..200 {
            let op = self.get(&format!("/api/v1/operations/{id}")).await;
            if !["queued", "running"].contains(&op["status"].as_str().unwrap()) {
                assert_eq!(op["status"], "succeeded", "{op}");
                return;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        panic!("configuration change did not finish");
    }
    /// Waits until no check is queued or running and each listed radio has a result.
    async fn settled(&self, radios: &[&str]) -> Vec<Value> {
        for _ in 0..600 {
            let items = self.checks().await;
            if items.iter().all(|i| i["checking"] == false)
                && radios.iter().all(|r| {
                    items
                        .iter()
                        .any(|i| i["radio_id"] == *r && i["check"].is_object())
                })
            {
                return items;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        panic!("radio checks did not settle");
    }
}
fn coordinator(id: &str, name: &str, backend: &str, port: u16, extra: &str) -> String {
    format!(
        "[[coordinators]]\nid=\"{id}\"\nname=\"{name}\"\nbackend=\"{backend}\"\ntransport=\"tcp:127.0.0.1:{port}\"\n{extra}"
    )
}
fn item<'a>(items: &'a [Value], radio: &str) -> &'a Value {
    &items.iter().find(|i| i["radio_id"] == radio).unwrap()["check"]
}

#[tokio::test]
async fn each_driver_is_verified_and_thread_wrong_silent_and_closed_radios_are_named() {
    let (_znp, znp) = emulator(env!("CARGO_BIN_EXE_zeesm-znp-emulator")).await;
    let (_ezsp, ezsp) = emulator(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator")).await;
    let (_deconz, deconz) = emulator(env!("CARGO_BIN_EXE_zeesm-deconz-emulator")).await;
    let (_xbee, xbee) = emulator(env!("CARGO_BIN_EXE_zeesm-xbee-emulator")).await;
    let (_other, other) = emulator(env!("CARGO_BIN_EXE_zeesm-znp-emulator")).await;
    let (thread, thread_port) = local_listener().await;
    tokio::spawn(thread_radio(thread));
    let (silent, silent_port) = local_listener().await;
    let ports = [
        znp,
        ezsp,
        deconz,
        xbee,
        other,
        thread_port,
        silent_port,
        ports::allocate(),
        ports::allocate(),
    ];
    let held = std::sync::Arc::new(tokio::sync::Mutex::new(vec![]));
    let keep = held.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = silent.accept().await {
            keep.lock().await.push(stream);
        }
    });
    // ports[7] stays closed; ports[8] serves the emulator backend, which has no firmware.
    let ids: Vec<String> = (0..9).map(|_| Uuid::new_v4().to_string()).collect();
    let config = [
        coordinator(&ids[0], "TI", "znp", ports[0], ""),
        coordinator(&ids[1], "Silicon Labs", "ezsp", ports[1], ""),
        coordinator(&ids[2], "ConBee", "deconz", ports[2], ""),
        coordinator(&ids[3], "XBee", "xbee", ports[3], "xbee={api_mode=2}\n"),
        coordinator(&ids[4], "Wrong driver", "ezsp", ports[4], ""),
        coordinator(&ids[5], "Thread", "znp", ports[5], ""),
        coordinator(&ids[6], "Silent", "deconz", ports[6], ""),
        coordinator(&ids[7], "Closed", "znp", ports[7], ""),
        coordinator(&ids[8], "Emulated", "emulator", ports[8], ""),
    ]
    .concat();
    let mut w = World::start(&config).await;
    // Startup checks nothing on its own.
    let items = w.checks().await;
    assert_eq!(items.len(), 8, "{items:?}");
    assert!(
        items
            .iter()
            .all(|i| i["check"].is_null() && i["checking"] == false)
    );

    for (radio, prefix) in [(0, "ZNP/"), (1, "EZSP/"), (2, "deCONZ/"), (3, "XBee/")] {
        let (status, check) = w.check(&ids[radio]).await;
        assert_eq!(status, 200, "{check}");
        assert_eq!(check["finding"], "zigbee_coordinator", "{check}");
        assert_eq!(check["verified"], true);
        assert_eq!(check["source"], "probe");
        // Z-Stack and Ember checks have run on real radios; deCONZ and XBee have not.
        assert_eq!(check["hardware_tested"], radio < 2, "{check}");
        assert_eq!(check["current"], true);
        assert!(
            check["firmware"].as_str().unwrap().starts_with(prefix),
            "{check}"
        );
        let ieee = check["ieee"].as_str().unwrap();
        assert!(ieee.len() == 18 && ieee.starts_with("0x"), "{check}");
    }
    let (_, wrong) = w.check(&ids[4]).await;
    assert_eq!(wrong["finding"], "other_driver", "{wrong}");
    assert_eq!(wrong["detected_driver"], "znp");
    assert_eq!(wrong["verified"], false);
    let (_, thread) = w.check(&ids[5]).await;
    assert_eq!(thread["finding"], "thread_radio", "{thread}");
    assert_eq!(thread["verified"], false);
    assert_eq!(thread["firmware"], THREAD_FIRMWARE);
    assert_eq!(thread["ieee"], format!("0x{}", hex::encode(THREAD_ADDRESS)));
    let (_, silent) = w.check(&ids[6]).await;
    assert_eq!(silent["finding"], "no_answer", "{silent}");
    assert!(silent.get("firmware").is_none());
    let (_, closed) = w.check(&ids[7]).await;
    assert_eq!(closed["finding"], "unreachable", "{closed}");
    assert_eq!(closed["reason"], "connection_failed");
    let (status, emulated) = w.check(&ids[8]).await;
    assert_eq!(status, 409, "{emulated}");
    let (status, _) = w.check(&Uuid::new_v4().to_string()).await;
    assert_eq!(status, 404);

    // Results survive a restart; the file is private and bounded.
    let before = w.checks().await;
    w.restart().await;
    assert_eq!(w.checks().await, before);
    let saved = w.dir.path().join("data/radio-checks.json");
    assert!(std::fs::metadata(&saved).unwrap().len() < 8192);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&saved).unwrap().permissions().mode() & 0o077,
            0
        );
    }
    // A damaged file is ignored rather than stopping the gateway.
    std::fs::write(&saved, b"{not json").unwrap();
    w.restart().await;
    assert!(w.checks().await.iter().all(|i| i["check"].is_null()));
}

#[tokio::test]
async fn adding_and_editing_radios_checks_them_once_and_removing_forgets_them() {
    let (_znp, znp) = emulator(env!("CARGO_BIN_EXE_zeesm-znp-emulator")).await;
    let (_deconz, deconz) = emulator(env!("CARGO_BIN_EXE_zeesm-deconz-emulator")).await;
    let (thread, thread_port) = local_listener().await;
    tokio::spawn(thread_radio(thread));
    let ports = [znp, deconz, thread_port];
    let w = World::start("").await;
    let (a, b) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    let radio = |id: &str, backend: &str, port: u16| json!({"id":id,"name":id,"backend":backend,"transport":format!("tcp:127.0.0.1:{port}"),"serial":null,"tls":null,"xbee":null});
    w.save(json!([
        radio(&a, "znp", ports[0]),
        radio(&b, "deconz", ports[1])
    ]))
    .await;
    let items = w.settled(&[&a, &b]).await;
    assert_eq!(item(&items, &a)["finding"], "zigbee_coordinator");
    assert_eq!(item(&items, &b)["finding"], "zigbee_coordinator");
    let unchanged = item(&items, &b)["checked_at"].clone();

    // Editing the first radio's connection checks only that radio again.
    tokio::time::sleep(Wait::from_millis(1100)).await;
    w.save(json!([
        radio(&a, "znp", ports[2]),
        radio(&b, "deconz", ports[1])
    ]))
    .await;
    let mut items = w.settled(&[&a, &b]).await;
    for _ in 0..300 {
        if item(&items, &a)["finding"] == "thread_radio" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
        items = w.settled(&[&a, &b]).await;
    }
    assert_eq!(item(&items, &a)["finding"], "thread_radio", "{items:?}");
    assert_eq!(item(&items, &a)["current"], true);
    assert_eq!(item(&items, &b)["checked_at"], unchanged);

    // Removing a radio forgets its result.
    w.save(json!([radio(&b, "deconz", ports[1])])).await;
    let items = w.checks().await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["radio_id"], b);
    tokio::time::sleep(Wait::from_millis(300)).await;
    let saved = std::fs::read_to_string(w.dir.path().join("data/radio-checks.json")).unwrap();
    assert!(!saved.contains(&a));
}

#[tokio::test]
async fn an_unsaved_radio_is_identified_once_and_its_driver_suggested() {
    let (_znp, znp) = emulator(env!("CARGO_BIN_EXE_zeesm-znp-emulator")).await;
    let (_ezsp, ezsp) = emulator(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator")).await;
    let (_saved, saved) = emulator(env!("CARGO_BIN_EXE_zeesm-znp-emulator")).await;
    let (thread, thread_port) = local_listener().await;
    tokio::spawn(thread_radio(thread));
    let id = Uuid::new_v4().to_string();
    let w = World::start(&coordinator(&id, "Saved", "znp", saved, "")).await;
    let tcp = |port: u16| format!("tcp:127.0.0.1:{port}");

    // The driver asked first answers: its name is kept, `ember` included.
    let (status, answer) = w
        .identify(json!({"backend":"znp","transport":tcp(znp)}))
        .await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["finding"], "zigbee_coordinator", "{answer}");
    assert_eq!(answer["driver"], "znp");
    assert!(answer["firmware"].as_str().unwrap().starts_with("ZNP/"));
    assert_eq!(answer["ieee"].as_str().unwrap().len(), 18);
    let read =
        chrono::DateTime::parse_from_rfc3339(answer["checked_at"].as_str().unwrap()).unwrap();
    assert!(
        (Utc::now() - read.with_timezone(&Utc)).num_seconds().abs() < 60,
        "{answer}"
    );
    let (_, ember) = w
        .identify(json!({"backend":"ember","transport":tcp(ezsp)}))
        .await;
    assert_eq!(ember["finding"], "zigbee_coordinator", "{ember}");
    assert_eq!(ember["driver"], "ember");
    // The Zigbee generation a network on the firmware runs as.
    assert_eq!(ember["zigbee_version"], "3.0", "{ember}");
    assert_eq!(ember["holder"], Value::Null);

    // A wrong driver or none: the firmware that answers chooses, and EZSP is offered as `ember`.
    let (_, wrong) = w
        .identify(json!({"backend":"deconz","transport":tcp(znp)}))
        .await;
    assert_eq!(wrong["finding"], "other_driver", "{wrong}");
    assert_eq!(wrong["detected_driver"], "znp");
    assert_eq!(wrong["driver"], "znp");
    let (_, unasked) = w.identify(json!({"transport":tcp(ezsp)})).await;
    assert_eq!(unasked["detected_driver"], "ezsp", "{unasked}");
    assert_eq!(unasked["driver"], "ember");

    // An OpenThread radio is offered ZigbeeHostStack where this build has it.
    let (_, thread) = w.identify(json!({"transport":tcp(thread_port)})).await;
    assert_eq!(thread["finding"], "thread_radio", "{thread}");
    assert_eq!(thread["firmware"], THREAD_FIRMWARE);
    let host_stack = if cfg!(feature = "radio-zhs") {
        json!("zhs")
    } else {
        Value::Null
    };
    assert_eq!(thread["driver"], host_stack);
    // ZigbeeHostStack runs a Zigbee 3.0 network on it and the Zigbee 4.0 key exchange itself.
    #[cfg(feature = "radio-zhs")]
    {
        assert_eq!(thread["zigbee_version"], "3.0", "{thread}");
        assert_eq!(thread["zigbee4_keys"], "host_stack", "{thread}");
    }
    #[cfg(feature = "radio-zhs")]
    {
        let (_, asked) = w
            .identify(json!({"backend":"zhs","transport":tcp(thread_port)}))
            .await;
        assert_eq!(asked["finding"], "zigbee_coordinator", "{asked}");
        assert_eq!(asked["driver"], "zhs");
    }

    // A closed port is unreachable whether or not a driver was asked first.
    let closed = tcp(ports::allocate());
    for body in [
        json!({"backend":"znp","transport":closed}),
        json!({"transport":closed}),
    ] {
        let (status, answer) = w.identify(body).await;
        assert_eq!(status, 200, "{answer}");
        assert_eq!(answer["finding"], "unreachable", "{answer}");
        assert_eq!(answer["reason"], "connection_failed");
        assert!(answer["driver"].is_null());
        assert!(answer["zigbee_version"].is_null());
    }

    // A serial port another program holds open is not opened: this test holds one.
    #[cfg(target_os = "linux")]
    {
        let port = w.dir.path().join("ttyUSB9");
        std::fs::write(&port, b"").unwrap();
        let _held = std::fs::File::open(&port).unwrap();
        let (status, answer) = w
            .identify(
                json!({"backend":"znp","transport":format!("serial:{}", port.display()),
                "serial":{"baud":115200,"flow_control":"none"}}),
            )
            .await;
        assert_eq!(status, 200, "{answer}");
        assert_eq!(answer["finding"], "unreachable", "{answer}");
        assert_eq!(answer["reason"], "in_use_elsewhere");
        let program = std::fs::read_to_string("/proc/self/comm").unwrap();
        assert_eq!(answer["holder"], program.trim(), "{answer}");
    }

    // A configured radio is checked from its coordinator; invalid settings are refused.
    let (status, configured) = w.identify(json!({"transport":tcp(saved)})).await;
    assert_eq!(status, 409, "{configured}");
    assert_eq!(configured["code"], "radio_configured", "{configured}");
    for body in [
        json!({"transport":"tcp:coordinator.local:6638"}),
        json!({"transport":"udp:127.0.0.1:6638"}),
        json!({"transport":"serial:/dev/ttyUSB0"}),
        json!({"backend":"emulator","transport":tcp(znp)}),
        json!({"backend":"zigate","transport":tcp(znp)}),
        json!({"transport":tcp(znp),"network":"x"}),
    ] {
        let (status, refused) = w.identify(body.clone()).await;
        assert_eq!(status, 422, "{body}: {refused}");
    }

    // Nothing is saved: the configured radio still has no check and no results file exists.
    assert!(
        w.checks().await.iter().all(|i| i["check"].is_null()),
        "{:?}",
        w.checks().await
    );
    assert!(!w.dir.path().join("data/radio-checks.json").exists());
}
