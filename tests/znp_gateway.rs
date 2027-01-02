#![cfg(feature = "radio-znp")]
use chrono::{Duration, Utc};
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration as Wait,
};
use tempfile::TempDir;
use uuid::Uuid;

const NETWORK: &str = "ed977a34-3374-4351-a328-53d363f0a376";
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct World {
    _dir: TempDir,
    config: PathBuf,
    daemon: Option<Process>,
    _radio: Process,
    client: Client,
    url: String,
    token: String,
    /// The daemon has started once; only a first start may move to a fresh API port.
    started: bool,
}
#[path = "support/ports.rs"]
mod ports;
fn port() -> u16 {
    ports::allocate()
}
impl World {
    async fn start(fault: bool) -> Self {
        Self::start_extra(fault, &[]).await
    }
    async fn start_extra(fault: bool, extra: &[&str]) -> Self {
        Self::start_with(fault, extra, true).await
    }
    /// Without `ready`, returns once the daemon is launched, before any device is described.
    async fn start_with(fault: bool, extra: &[&str], ready: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let api = port();
        let token = hex::encode(rand::random::<[u8; 32]>());
        let token_path = dir.path().join("token");
        std::fs::write(&token_path, &token).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let config = dir.path().join("zeesm.toml");
        let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-znp-emulator"));
        command
            .args(["--fragment"])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        if fault {
            command.arg("--drop-first-toggle-reply");
        }
        command.args(extra);
        let (radio_child, radio) = ports::listen(&mut command, "zeesm-znp-emulator").await;
        std::fs::write(&config, format!("schema_version=1\ndata_dir={:?}\n[device_setup]\nenabled=false\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:{api}\"\ntoken_file={:?}\n[[networks]]\nid=\"{NETWORK}\"\nname=\"Native ZNP fixture\"\nbackend=\"znp\"\ntransport=\"tcp:127.0.0.1:{radio}\"\nmode=\"attach\"\n", dir.path().join("data").to_string_lossy(), token_path.to_string_lossy())).unwrap();
        let mut w = Self {
            _dir: dir,
            config,
            daemon: None,
            _radio: Process(radio_child),
            client: Client::builder()
                // The daemon closes idle keep-alive connections after 5 s; reusing one
                // at that boundary fails the request, so the test client drops them first.
                .pool_idle_timeout(std::time::Duration::from_secs(1))
                .build()
                .unwrap(),
            url: format!("http://127.0.0.1:{api}"),
            token,
            started: false,
        };
        if ready {
            w.restart().await;
        } else {
            w.launch().await;
        }
        w
    }
    async fn launch(&mut self) {
        self.daemon.take();
        let child = ports::world_daemon(
            &self.config,
            self._dir.path(),
            &mut self.url,
            &mut self.started,
            None,
        )
        .await;
        self.daemon = Some(Process(child));
    }
    async fn restart(&mut self) {
        self.launch().await;
        for _ in 0..200 {
            if let Ok(r) = self
                .client
                .get(format!("{}/api/v1/resources", self.url))
                .bearer_auth(&self.token)
                .send()
                .await
                && let Ok(v) = r.json::<Value>().await
                // The fixture relay; a commissioned Green Power switch may be listed too.
                && let Some(relay) = v["items"].as_array().and_then(|items| {
                    items.iter().find(|r| {
                        r["components"]
                            .as_array()
                            .is_some_and(|c| c.len() >= 3)
                    })
                })
            {
                let state = self
                    .get(&format!(
                        "/api/v1/resources/{}/state",
                        relay["id"].as_str().unwrap()
                    ))
                    .await;
                if state["items"].as_array().is_some_and(|s| {
                    s.len()
                        == relay["components"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .flat_map(|c| c["capabilities"].as_array().unwrap())
                            .map(|cap| cap["properties"].as_object().unwrap().len())
                            .sum::<usize>()
                        && s.iter().all(|x| x["observation"]["stale"] == false)
                }) {
                    return;
                }
            }
            tokio::time::sleep(Wait::from_millis(200)).await;
        }
        panic!("native ZNP discovery did not finish");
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
    async fn submit(&self, request: &Value) -> Value {
        let response = self
            .client
            .post(format!("{}/api/v1/operations", self.url))
            .bearer_auth(&self.token)
            .json(request)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
        response.json().await.unwrap()
    }
    async fn complete(&self, id: &str) -> Value {
        for _ in 0..250 {
            let operation = self.get(&format!("/api/v1/operations/{id}")).await;
            if !["queued", "running"].contains(&operation["status"].as_str().unwrap()) {
                return operation;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        panic!("native ZNP command did not finish");
    }
    async fn execute(&self, kind: &str, id: &str, action: &str, arguments: Value) -> Value {
        let accepted = self.submit(&request(kind, id, action, arguments)).await;
        self.complete(accepted["operation_id"].as_str().unwrap())
            .await
    }
    async fn wait_value(&self, resource: &str, component: &str, property: &str, expected: Value) {
        let path = format!("{component}/{property}");
        for _ in 0..200 {
            let state = self
                .get(&format!("/api/v1/resources/{resource}/state"))
                .await;
            if state["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["path"] == path && v["observation"]["value"] == expected)
            {
                return;
            }
            tokio::time::sleep(Wait::from_millis(25)).await;
        }
        panic!("expected observed state was not received");
    }
}
fn request(kind: &str, id: &str, action: &str, arguments: Value) -> Value {
    json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339_opts(chrono::SecondsFormat::Millis,true),"target":{"kind":kind,"id":id},"action":action,"arguments":arguments,"timeout_ms":3000})
}
fn component<'a>(resource: &'a Value, key: &str) -> &'a str {
    resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == key)
        .unwrap()["id"]
        .as_str()
        .unwrap()
}

struct Task(tokio::task::JoinHandle<()>);
impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn native_znp_serial_transport_controls_through_a_pseudo_terminal_and_holds_lease() {
    use tokio_serial::SerialPort;
    let mut w = World::start(false).await;
    w.daemon.take();
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    let target = config.networks[0]
        .transport
        .strip_prefix("tcp:")
        .unwrap()
        .to_owned();
    let (mut master, mut slave) = tokio_serial::SerialStream::pair().unwrap();
    slave.set_exclusive(false).unwrap();
    // Keep the fixture's slave alive to avoid master EIO before startup, but
    // release its advisory lock so the daemon can acquire exclusive ownership.
    {
        use std::os::fd::AsRawFd;
        assert_eq!(unsafe { libc::flock(slave.as_raw_fd(), libc::LOCK_UN) }, 0);
    }
    let path = slave.name().unwrap();
    let _proxy = Task(tokio::spawn(async move {
        let mut tcp = tokio::net::TcpStream::connect(target).await.unwrap();
        let _ = tokio::io::copy_bidirectional(&mut master, &mut tcp).await;
    }));
    config.networks[0].transport = format!("serial:{path}");
    config.networks[0].serial = Some(zeesm::config::Serial {
        baud: 115200,
        flow_control: "none".into(),
    });
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    let second = zeesm::transport::connect(&config.networks[0]).await;
    assert!(second.is_err(), "a second owner must be refused");
    assert!(second.err().unwrap().to_string().contains("already owned"));
    let resources = w.get("/api/v1/resources").await;
    let r = &resources["items"][0];
    let first = component(r, "output");
    assert_eq!(
        w.execute("component", first, "switch.set", json!({"on":true}))
            .await["status"],
        "succeeded"
    );
    w.wait_value(r["id"].as_str().unwrap(), first, "on", json!(true))
        .await;
}

fn certificate(dir: &std::path::Path, prefix: &str) -> zeesm::config::Tls {
    let key = dir.join(format!("{prefix}.key"));
    let cert = dir.join(format!("{prefix}.pem"));
    assert!(
        Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-sha256",
                "-days",
                "1",
                "-subj",
                "/CN=coordinator.test",
                "-addext",
                "subjectAltName=DNS:coordinator.test",
                "-addext",
                "basicConstraints=critical,CA:FALSE",
                "-addext",
                "extendedKeyUsage=serverAuth,clientAuth",
                "-keyout"
            ])
            .arg(&key)
            .arg("-out")
            .arg(&cert)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    zeesm::config::Tls {
        certificate_file: cert,
        private_key_file: key,
    }
}

#[tokio::test]
async fn native_znp_tls_transport_verifies_server_and_client_identity() {
    use rustls::pki_types::pem::PemObject;
    use std::sync::Arc;
    let mut w = World::start(false).await;
    w.daemon.take();
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    let target = config.networks[0]
        .transport
        .strip_prefix("tcp:")
        .unwrap()
        .to_owned();
    let identity = certificate(w._dir.path(), "trusted");
    let unrelated = certificate(w._dir.path(), "unrelated");
    let cert = std::fs::read(&identity.certificate_file).unwrap();
    let key = std::fs::read(&identity.private_key_file).unwrap();
    let certs = rustls::pki_types::CertificateDer::pem_slice_iter(&cert)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certs[0].clone()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
        Arc::new(roots),
        provider.clone(),
    )
    .build()
    .unwrap();
    let server = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .unwrap()
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            certs,
            rustls::pki_types::PrivateKeyDer::from_pem_slice(&key).unwrap(),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let _proxy = Task(tokio::spawn(async move {
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted=listener.accept()=>{let (stream,_)=accepted.unwrap();let acceptor=acceptor.clone();let target=target.clone();tasks.spawn(async move{if let Ok(Ok(mut tls))=tokio::time::timeout(Wait::from_secs(3),acceptor.accept(stream)).await{let mut tcp=tokio::net::TcpStream::connect(target).await.unwrap();let _=tokio::io::copy_bidirectional(&mut tls,&mut tcp).await;}});},
                _=tasks.join_next(),if !tasks.is_empty()=>{},
            }
        }
    }));
    config.networks[0].transport = format!("tls:{address}");
    config.networks[0].tls = Some(zeesm::config::ClientTls {
        server_name: "coordinator.test".into(),
        ca_file: identity.certificate_file.clone(),
        client_identity: Some(identity),
    });
    let mut wrong_name = config.networks[0].clone();
    wrong_name.tls.as_mut().unwrap().server_name = "incorrect.test".into();
    assert!(zeesm::transport::connect(&wrong_name).await.is_err());
    let mut wrong_ca = config.networks[0].clone();
    wrong_ca.tls.as_mut().unwrap().ca_file = unrelated.certificate_file;
    assert!(zeesm::transport::connect(&wrong_ca).await.is_err());
    let mut no_identity = config.networks[0].clone();
    no_identity.tls.as_mut().unwrap().client_identity = None;
    if let Ok(stream) = zeesm::transport::connect(&no_identity).await {
        let link = zeesm::backends::znp_link::Link::open(stream);
        assert!(
            link.request(
                1,
                1,
                vec![],
                tokio::time::Instant::now() + Wait::from_secs(2)
            )
            .await
            .is_err()
        );
        link.close();
        tokio::time::sleep(Wait::from_millis(30)).await;
    }
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    let resources = w.get("/api/v1/resources").await;
    let r = &resources["items"][0];
    let first = component(r, "output");
    assert_eq!(
        w.execute("component", first, "switch.set", json!({"on":true}))
            .await["status"],
        "succeeded"
    );
    w.wait_value(r["id"].as_str().unwrap(), first, "on", json!(true))
        .await;
}

#[tokio::test]
async fn native_znp_discovers_controls_and_recovers_two_endpoint_device() {
    let mut w = World::start(false).await;
    let resources = w.get("/api/v1/resources").await;
    let resource = &resources["items"][0];
    assert_eq!(resource["manufacturer"], "zeesm protocol fixture");
    assert_eq!(resource["model"], "ZNP two-channel relay");
    assert_eq!(resource["profile_id"], "standard.composite");
    let id = resource["id"].as_str().unwrap();
    let interview = w.get(&format!("/api/v1/resources/{id}/interview")).await;
    assert_eq!(interview["descriptor"]["firmware"], "1.2.3");
    assert_eq!(
        interview["descriptor"]["identity_bytes"]["4"],
        json!(b"zeesm protocol fixture".to_vec())
    );
    assert_eq!(interview["endpoints"][0]["profile_id"], 260);
    assert_eq!(interview["endpoints"][0]["device_id"], 256);
    assert_eq!(interview["endpoints"][1]["id"], 2);
    let first = component(resource, "output");
    let second = component(resource, "ep2.output");
    let temperature = component(resource, "temperature");
    w.wait_value(id, temperature, "temperature", json!(21.5))
        .await;
    // Z-Stack reports the last-hop LQI with each frame; AF_INCOMING_MSG has no RSSI.
    let signal = w.get(&format!("/api/v1/resources/{id}/signal")).await;
    assert!(signal["last_heard_at"].is_string(), "{signal}");
    assert_eq!(signal["lqi"], 200, "{signal}");
    assert_eq!(signal["rssi"], Value::Null, "{signal}");
    assert_eq!(
        signal["reported_by_backend"],
        json!({"lqi":true,"rssi":false}),
        "{signal}"
    );
    let operation = w
        .execute("component", second, "switch.set", json!({"on":true}))
        .await;
    assert_eq!(operation["status"], "succeeded", "{operation}");
    assert!(
        operation["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "protocol_response" && e["source"] == "znp")
    );
    w.wait_value(id, second, "on", json!(true)).await;
    w.wait_value(id, first, "on", json!(false)).await;
    assert_eq!(
        w.execute("component", first, "device.read", json!({}))
            .await["status"],
        "succeeded"
    );
    let scan = w
        .execute("network", NETWORK, "diagnostics.scan", json!({}))
        .await;
    assert_eq!(scan["status"], "succeeded");
    assert_eq!(scan["result"]["channel"], 15);
    assert_eq!(
        w.execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":0})
        )
        .await["status"],
        "succeeded"
    );
    w.restart().await;
    let after = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(after["components"], resource["components"]);
    w.wait_value(id, second, "on", json!(true)).await;
}

#[tokio::test]
async fn native_znp_lost_toggle_reply_is_unknown_and_never_replayed() {
    let w = World::start_extra(true, &["--announce-once"]).await;
    let resources = w.get("/api/v1/resources").await;
    let r = &resources["items"][0];
    let id = r["id"].as_str().unwrap();
    let first = component(r, "output");
    let command = request("component", first, "switch.toggle", json!({}));
    let accepted = w.submit(&command).await;
    let operation = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(operation["status"], "unknown", "{operation}");
    w.wait_value(id, first, "on", json!(true)).await;
    let retried = w.submit(&command).await;
    assert_eq!(retried["operation_id"], accepted["operation_id"]);
    let read = w
        .execute("component", first, "device.read", json!({}))
        .await;
    assert_eq!(read["status"], "succeeded", "{read}");
    w.wait_value(id, first, "on", json!(true)).await;
}

#[tokio::test]
async fn native_znp_group_changes_require_device_cleanup_and_readback() {
    let mut w = World::start_extra(false, &["--reject-first-group-removal"]).await;
    let resources = w.get("/api/v1/resources").await;
    let r = &resources["items"][0];
    let id = r["id"].as_str().unwrap();
    let first = component(r, "output");
    let second = component(r, "ep2.output");
    let created = w
        .execute(
            "network",
            NETWORK,
            "group.create",
            json!({"name":"Both","zigbee_group_id":87,"members":[first,second]}),
        )
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    let group = created["result"]["group_id"].as_str().unwrap();
    assert_eq!(
        w.execute("group", group, "group.switch.set", json!({"on":true}))
            .await["status"],
        "succeeded"
    );
    w.wait_value(id, first, "on", json!(true)).await;
    w.wait_value(id, second, "on", json!(true)).await;
    let changed = w
        .execute(
            "group",
            group,
            "group.members.set",
            json!({"members":[first]}),
        )
        .await;
    assert_eq!(changed["status"], "failed", "{changed}");
    let before = w.get(&format!("/api/v1/groups/{group}")).await;
    assert_eq!(before["pending_removals"], json!([second]));
    let rejected = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&request(
            "group",
            group,
            "group.switch.set",
            json!({"on":false}),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), 409);
    w.restart().await;
    // The pending removal survives the restart, and reconciliation retries it by itself once
    // the network is ready: the device accepts it this time.
    let mut cleared = Value::Null;
    for _ in 0..150 {
        let current = w.get(&format!("/api/v1/groups/{group}")).await;
        if current["pending_removals"] == json!([]) && current["status"] == "confirmed" {
            cleared = current;
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert_eq!(cleared["confirmed_members"], json!([first]), "{cleared}");
    let operations = w.get("/api/v1/operations?limit=250").await;
    let reconciled = operations["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["action"] == "device.reconcile")
        .cloned()
        .unwrap_or_else(|| panic!("no reconciliation: {operations}"));
    assert_eq!(reconciled["status"], "succeeded", "{reconciled}");
    let removal = reconciled["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["kind"] == "group" && o["present"] == false)
        .cloned()
        .unwrap_or_else(|| panic!("no group removal: {reconciled}"));
    assert_eq!(removal["status"], "reapplied", "{reconciled}");
    let reconciled = w
        .execute(
            "group",
            group,
            "group.members.set",
            json!({"members":[first]}),
        )
        .await;
    assert_eq!(reconciled["status"], "succeeded", "{reconciled}");
    let after = w.get(&format!("/api/v1/groups/{group}")).await;
    assert_eq!(after["pending_removals"], json!([]));
    assert_eq!(after["confirmed_members"], json!([first]));
    assert_eq!(
        w.execute("group", group, "group.switch.set", json!({"on":false}))
            .await["status"],
        "succeeded"
    );
    w.wait_value(id, first, "on", json!(false)).await;
    w.wait_value(id, second, "on", json!(true)).await;
    assert_eq!(
        w.execute("group", group, "group.remove", json!({})).await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn native_znp_refuses_changed_network_identity_without_resetting_inventory() {
    let mut w = World::start(false).await;
    let before = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(before["coordinator_identity"]["pan_id"], 6754);
    let resources = w.get("/api/v1/resources").await;
    let first = component(&resources["items"][0], "output");
    let config = zeesm::config::Config::load(&w.config).unwrap();
    let address = config.networks[0].transport.strip_prefix("tcp:").unwrap();
    w._radio.0.kill().unwrap();
    let _ = w._radio.0.wait();
    w._radio.0.wait().unwrap();
    w._radio = Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm-znp-emulator"))
            .args(["--listen", address, "--pan-id", "6755"])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let mut mismatch = false;
    for _ in 0..50 {
        let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        if network["state"] == "degraded" {
            assert_eq!(
                network["coordinator_identity"],
                before["coordinator_identity"]
            );
            assert!(
                network["error"]
                    .as_str()
                    .unwrap()
                    .contains("identity mismatch")
            );
            mismatch = true;
            break;
        }
        tokio::time::sleep(Wait::from_millis(150)).await;
    }
    assert!(mismatch, "different PAN must not become ready");
    let rejected = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&request(
            "component",
            first,
            "switch.set",
            json!({"on":true}),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), 503);
    let unchanged = w.get("/api/v1/resources").await;
    assert_eq!(unchanged["items"][0]["id"], resources["items"][0]["id"]);
    assert_eq!(unchanged["items"][0]["availability"], "unavailable");
    w._radio.0.kill().unwrap();
    let _ = w._radio.0.wait();
    w._radio.0.wait().unwrap();
    w._radio = Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm-znp-emulator"))
            .args(["--listen", address])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let mut recovered = false;
    for _ in 0..50 {
        let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        if network["state"] == "ready" {
            assert!(network["error"].is_null());
            // SYS_VERSION 2,1,3,0,0 with build 1 keeps its raw identity and gains a readable name.
            assert_eq!(network["firmware"], "ZNP/2.1/3.0.0/1");
            assert_eq!(network["firmware_version"], "Z-Stack 3.x.0 build 1 (3.0.0)");
            assert_eq!(network["zigbee_version"], "3.0");
            recovered = true;
            break;
        }
        tokio::time::sleep(Wait::from_millis(150)).await;
    }
    assert!(recovered);
    w.wait_value(
        resources["items"][0]["id"].as_str().unwrap(),
        first,
        "on",
        json!(false),
    )
    .await;
}

#[tokio::test]
async fn native_znp_bindings_use_paginated_readback_and_survive_restart() {
    let mut w = World::start(false).await;
    let resources = w.get("/api/v1/resources").await;
    let r = &resources["items"][0];
    let first = component(r, "output");
    let second = component(r, "ep2.output");
    let group = w
        .execute(
            "network",
            NETWORK,
            "group.create",
            json!({"name":"Binding destination","zigbee_group_id":89,"members":[second]}),
        )
        .await;
    assert_eq!(group["status"], "succeeded");
    let group = group["result"]["group_id"].as_str().unwrap();
    let device = w
        .execute(
            "network",
            NETWORK,
            "binding.set",
            json!({"source":first,"cluster":6,"destination":{"kind":"component","id":second}}),
        )
        .await;
    assert_eq!(device["status"], "succeeded", "{device}");
    let device = device["result"]["binding_id"].as_str().unwrap();
    let multicast = w
        .execute(
            "network",
            NETWORK,
            "binding.set",
            json!({"source":first,"cluster":6,"destination":{"kind":"group","id":group}}),
        )
        .await;
    assert_eq!(multicast["status"], "succeeded", "{multicast}");
    let multicast = multicast["result"]["binding_id"].as_str().unwrap();
    assert_eq!(
        w.execute("binding", device, "binding.read", json!({}))
            .await["status"],
        "succeeded"
    );
    w.restart().await;
    assert_eq!(
        w.execute("binding", multicast, "binding.read", json!({}))
            .await["status"],
        "succeeded"
    );
    assert_eq!(
        w.execute("binding", device, "binding.remove", json!({}))
            .await["status"],
        "succeeded"
    );
    assert_eq!(
        w.execute("binding", multicast, "binding.remove", json!({}))
            .await["status"],
        "succeeded"
    );
    assert_eq!(
        w.execute("group", group, "group.remove", json!({})).await["status"],
        "succeeded"
    );
    let unsupported = w
        .execute(
            "network",
            NETWORK,
            "binding.set",
            json!({"source":first,"cluster":0xef00,"destination":{"kind":"component","id":second}}),
        )
        .await;
    assert_eq!(unsupported["status"], "failed", "{unsupported}");
}

#[tokio::test]
async fn native_znp_device_and_host_scenes_store_read_recall_and_cleanup() {
    let mut w = World::start(false).await;
    let resources = w.get("/api/v1/resources").await;
    let r = &resources["items"][0];
    let resource = r["id"].as_str().unwrap();
    let first = component(r, "output");
    let second = component(r, "ep2.output");
    let group = w
        .execute(
            "network",
            NETWORK,
            "group.create",
            json!({"name":"Scene lights","zigbee_group_id":90,"members":[first,second]}),
        )
        .await;
    assert_eq!(group["status"], "succeeded");
    let group = group["result"]["group_id"].as_str().unwrap();
    let scene_args = json!({"name":"Evening","execution":"device","group_id":group,"zigbee_scene_id":3,"values":[{"component_id":first,"values":{"on":true}},{"component_id":second,"values":{"on":false}}]});
    let stored = w
        .execute("network", NETWORK, "scene.store", scene_args.clone())
        .await;
    assert_eq!(stored["status"], "succeeded", "{stored}");
    let scene = stored["result"]["scene_id"].as_str().unwrap();
    assert_eq!(
        w.execute("scene", scene, "scene.read", json!({})).await["status"],
        "succeeded"
    );
    assert_eq!(
        w.execute("scene", scene, "scene.recall", json!({})).await["status"],
        "succeeded"
    );
    w.wait_value(resource, first, "on", json!(true)).await;
    w.wait_value(resource, second, "on", json!(false)).await;
    w.restart().await;
    assert_eq!(
        w.execute("scene", scene, "scene.read", json!({})).await["status"],
        "succeeded"
    );
    let mut changed = scene_args;
    changed["values"] = json!([{"component_id":first,"values":{"on":false}}]);
    let updated = w.execute("scene", scene, "scene.store", changed).await;
    assert_eq!(updated["status"], "succeeded", "{updated}");
    assert_eq!(updated["outcomes"].as_array().unwrap().len(), 2);
    assert_eq!(
        w.execute("scene", scene, "scene.recall", json!({})).await["status"],
        "succeeded"
    );
    w.wait_value(resource, first, "on", json!(false)).await;
    assert_eq!(
        w.execute("scene", scene, "scene.remove", json!({})).await["status"],
        "succeeded"
    );
    let host=w.execute("network",NETWORK,"scene.store",json!({"name":"Host lights","execution":"host","values":[{"component_id":second,"values":{"on":true}}]})).await;
    assert_eq!(host["status"], "succeeded");
    let host = host["result"]["scene_id"].as_str().unwrap();
    let recalled = w.execute("scene", host, "scene.recall", json!({})).await;
    assert_eq!(recalled["status"], "succeeded", "{recalled}");
    w.wait_value(resource, second, "on", json!(true)).await;
    assert_eq!(
        w.execute("scene", host, "scene.remove", json!({})).await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn native_znp_standard_sensors_and_level_control_use_typed_profiles() {
    let mut w = World::start_extra(false, &["--standard-capabilities"]).await;
    let data = w.get("/api/v1/resources").await;
    let resource = &data["items"][0];
    let id = resource["id"].as_str().unwrap();
    assert_eq!(resource["components"].as_array().unwrap().len(), 8);
    for (property, value) in [
        ("humidity", json!(45.5)),
        ("battery", json!(55.0)),
        ("illuminance", json!(100.0)),
        ("occupancy", json!(true)),
        ("level", json!(127)),
    ] {
        w.wait_value(id, component(resource, property), property, value)
            .await;
    }
    let level = component(resource, "level");
    assert_eq!(
        w.execute(
            "component",
            level,
            "level.set",
            json!({"level":200,"transition_ms":250,"with_on_off":true})
        )
        .await["status"],
        "succeeded"
    );
    w.wait_value(id, level, "level", json!(200)).await;
    w.wait_value(id, component(resource, "output"), "on", json!(true))
        .await;
    assert_eq!(
        w.execute(
            "component",
            level,
            "level.set",
            json!({"level":0,"with_on_off":false})
        )
        .await["status"],
        "succeeded"
    );
    w.wait_value(id, level, "level", json!(0)).await;
    w.wait_value(id, component(resource, "output"), "on", json!(true))
        .await;
    assert_eq!(
        w.execute("component", level, "device.read", json!({}))
            .await["status"],
        "succeeded"
    );
    w.restart().await;
    w.wait_value(id, level, "level", json!(0)).await;
}
/// A KAJPLATS bulb reports On/Off after a command but not its level: the gateway reads the
/// level back, so the state shows the level the bulb holds.
#[tokio::test]
async fn native_znp_reads_a_kajplats_level_back_after_its_command() {
    let w = World::start_extra(
        false,
        &[
            "--standard-capabilities",
            "--identity",
            "kajplats",
            "--unreported-level",
        ],
    )
    .await;
    let data = w.get("/api/v1/resources").await;
    let resource = &data["items"][0];
    assert_eq!(
        resource["model"], "KAJPLATS E27 WS globe 470lm",
        "{resource}"
    );
    let id = resource["id"].as_str().unwrap();
    let level = component(resource, "level");
    w.wait_value(id, level, "level", json!(127)).await;
    assert_eq!(
        w.execute(
            "component",
            level,
            "level.set",
            json!({"level":200,"with_on_off":true})
        )
        .await["status"],
        "succeeded"
    );
    w.wait_value(id, level, "level", json!(200)).await;
    w.wait_value(id, component(resource, "output"), "on", json!(true))
        .await;
}
#[tokio::test]
async fn native_znp_invalid_sensor_values_are_unknown_observations() {
    let w = World::start_extra(
        false,
        &["--standard-capabilities", "--invalid-standard-values"],
    )
    .await;
    let data = w.get("/api/v1/resources").await;
    let resource = &data["items"][0];
    let id = resource["id"].as_str().unwrap();
    let state = w.get(&format!("/api/v1/resources/{id}/state")).await;
    for property in ["humidity", "battery", "illuminance", "level", "temperature"] {
        let path = format!("{}/{property}", component(resource, property));
        let observation = &state["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["path"] == path)
            .unwrap()["observation"];
        assert!(observation["value"].is_null(), "{observation}");
        assert_eq!(observation["quality"], "unknown");
    }
}

include!("support/reporting.rs");

include!("support/interview.rs");
include!("support/znp_interview_status.rs");
include!("support/znp_identity_read.rs");
include!("support/znp_moved_devices.rs");
include!("support/leave.rs");
include!("support/native_shutdown.rs");

#[path = "support/native_features.rs"]
mod native_feature_tests;

#[path = "support/znp_backup.rs"]
mod backup_tests;

#[path = "support/native_color.rs"]
mod native_color_tests;

#[path = "support/native_host_scenes.rs"]
mod host_scene_tests;

#[path = "support/native_device_scenes.rs"]
mod device_scene_tests;

#[path = "support/native_button_events.rs"]
mod button_event_tests;

#[path = "support/green_power.rs"]
mod green_power_tests;
/// Green Power broadcast failures the ZNP emulator models.
const GREEN_POWER_FAILURES: &[&str] = &["refuse", "unconfirmed"];
use button_event_tests::stream as gp_stream;

/// Z-Stack builds from 20210708 can pair through a single router.
const ROUTER_PAIRING: &[&str] = &["--build", "20240710"];
/// How the coordinator takes install codes: the pairing-audit line for the published example
/// and whether 6-, 8- and 12-byte codes are accepted; `None` without support.
const INSTALL_CODES: Option<(&str, bool)> = Some(("install code 00124b00aabbccdd code 18", false));
#[path = "support/native_pairing.rs"]
mod native_pairing_tests;

#[path = "support/native_network_lifecycle.rs"]
mod network_lifecycle_tests;

#[path = "support/native_ota.rs"]
mod native_ota;

/// A Z-Stack world whose OTA client is the sleepy OTA client.
async fn sleepy_world(extra: &[&str]) -> World {
    let mut args = vec!["--ota-client"];
    args.extend(extra);
    World::start_extra(false, &args).await
}
#[path = "support/native_topology.rs"]
mod native_topology;
#[path = "support/sleepy_ota.rs"]
mod sleepy_ota_tests;

#[path = "support/znp_channel.rs"]
mod channel_tests;

#[tokio::test]
async fn native_znp_keeps_the_link_when_a_known_device_does_not_answer() {
    let mut w = World::start_extra(
        false,
        &[
            "--silent-address-requests",
            "--address-manager",
            "unsupported",
        ],
    )
    .await;
    // After a restart the coordinator rejects the address manager lookup as an unknown
    // command and the known device is asked for its address and never answers.
    w.restart().await;
    tokio::time::sleep(Wait::from_secs(14)).await;
    let runtime = w.get("/api/v1/runtime").await.to_string();
    let ready: u64 = runtime
        .split("\"ready_seconds\":")
        .nth(1)
        .and_then(|rest| rest.split([',', '}']).next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{runtime}"));
    assert!(ready >= 12, "the coordinator link was reopened: {runtime}");
    assert_eq!(
        w.execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60})
        )
        .await["status"],
        "succeeded"
    );
}

/// Every connection to the coordinator starts inside a frame, with a false start byte the
/// first frame completes: the framing error is skipped and logged, and the network attaches,
/// discovers its device and carries commands.
#[tokio::test]
async fn native_znp_attaches_to_a_connection_that_starts_inside_a_frame() {
    let w = World::start_extra(false, &["--attach-mid-frame"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let op = w
        .execute(
            "component",
            component(&resource, "output"),
            "switch.set",
            json!({"on": true}),
        )
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let lines = reply_flood_tests::warnings(&w).await;
    assert!(
        lines
            .iter()
            .any(|line| line.contains("MT framing error skipped")),
        "{lines:?}"
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("connection unavailable")),
        "{lines:?}"
    );
}

/// The coordinator answers each AF data request ZBufferFull twice before it takes one: the
/// gateway sends it again after a pause, within the request's deadline, so the interview,
/// the reads and commands succeed.
#[tokio::test]
async fn native_znp_retries_af_requests_the_coordinator_had_no_buffer_for() {
    let w = World::start_extra(false, &["--buffer-full", "2"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let second = component(&resource, "ep2.output");
    for on in [true, false] {
        let op = w
            .execute("component", second, "switch.set", json!({"on": on}))
            .await;
        assert_eq!(op["status"], "succeeded", "{op}");
    }
}

/// While the frame observer waits for the address manager's answer about an unknown sender,
/// 300 reports pass the link's 128-frame indication buffer: the observer reports lost input
/// (a coordinator_input_lost gap on the device's button events) and reads on, and the link
/// stays up.
#[tokio::test]
async fn native_znp_reports_lost_input_when_its_observer_falls_behind_and_keeps_the_link() {
    let w = World::start_extra(false, &["--button-events", "--lookup-burst", "300"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let second = component(&resource, "ep2.output");
    let mut socket = gp_stream::connect(&w.url, &w.token).await;
    gp_stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
    )
    .await;
    // The command's answer is followed by the unknown sender's report.
    let op = w
        .execute("component", second, "switch.set", json!({"on": true}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let mut gap = Value::Null;
    for _ in 0..20 {
        let event = gp_stream::events(&mut socket, 1).await.remove(0);
        if event["data"]["event"] == "gap" {
            gap = event;
            break;
        }
    }
    assert_eq!(
        gap["data"]["parameters"]["reason"], "coordinator_input_lost",
        "{gap}"
    );
    let lines = reply_flood_tests::warnings(&w).await;
    assert!(
        lines
            .iter()
            .any(|line| line.contains("Z-Stack frames dropped")),
        "{lines:?}"
    );
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["state"], "ready", "{network}");
    let off = w
        .execute("component", second, "switch.set", json!({"on": false}))
        .await;
    assert_eq!(off["status"], "succeeded", "{off}");
    assert!(
        !reply_flood_tests::warnings(&w)
            .await
            .iter()
            .any(|line| line.contains("connection unavailable")),
    );
}

#[tokio::test]
async fn native_znp_shows_a_battery_device_online_when_the_network_is_ready_again() {
    // After a restart the device does not announce, never answers an address request and the
    // coordinator cannot look its address up, so nothing proves it reachable. Being battery
    // powered, it still reads as online on the running network with a fresh window.
    let mut w = World::start_extra(
        false,
        &[
            "--standard-capabilities",
            "--silent-address-requests",
            "--announce-once",
            "--address-manager",
            "unsupported",
        ],
    )
    .await;
    let id = w.get("/api/v1/resources").await["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    w.launch().await;
    let mut device = Value::Null;
    for _ in 0..150 {
        if w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"] == "ready" {
            device = w.get(&format!("/api/v1/resources/{id}")).await;
            break;
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    assert_eq!(device["availability"], "online", "{device}");
}

/// The known device answers a command after a restart, so its address was recovered.
async fn assert_reachable(w: &World) {
    let resources = w.get("/api/v1/resources").await;
    let r = &resources["items"][0];
    let first = component(r, "output");
    for _ in 0..20 {
        if w.execute("component", first, "switch.set", json!({"on":true}))
            .await["status"]
            == "succeeded"
        {
            w.wait_value(r["id"].as_str().unwrap(), first, "on", json!(true))
                .await;
            return;
        }
        tokio::time::sleep(Wait::from_millis(500)).await;
    }
    panic!("the known device was not recovered after the restart");
}

#[tokio::test]
async fn native_znp_writes_multi_step_manufacturer_settings_in_order() {
    // Aqara gas detector: the buzzer choice is a command value and then the manual-mute flag,
    // two manufacturer-specific writes on 0xFCC0 with the Lumi code, each answered.
    let audit = tempfile::NamedTempFile::new().unwrap();
    let path = audit.path().to_str().unwrap().to_owned();
    let w = World::start_with(false, &["--lumi-gas", "--write-audit", &path], false).await;
    let mut vendor = None;
    for _ in 0..200 {
        if let Ok(r) = w
            .client
            .get(format!("{}/api/v1/resources", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            && let Ok(v) = r.json::<Value>().await
            && let Some(c) = v["items"][0]["components"]
                .as_array()
                .and_then(|c| c.iter().find(|c| c["key"] == "vendor"))
            && v["items"][0]["availability"] == "online"
        {
            vendor = c["id"].as_str().map(str::to_owned);
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    let vendor = vendor.expect("the gas detector was not interviewed");
    let done = w
        .execute(
            "component",
            &vendor,
            "vendor.set",
            json!({"buzzer":"alarm"}),
        )
        .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(
        std::fs::read_to_string(audit.path())
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["fcc0 3f0123013c0000", "fcc0 26012000"]
    );
}
#[tokio::test]
async fn native_znp_finds_a_device_its_address_manager_lost_over_the_air() {
    // After a restart the address manager knows only the short address; the device answers
    // the over-the-air network address request.
    let mut w =
        World::start_extra(false, &["--announce-once", "--address-manager", "nwk-only"]).await;
    w.restart().await;
    assert_reachable(&w).await;
}
#[tokio::test]
async fn native_znp_recovers_a_sleeping_device_without_an_announcement() {
    // The device never answers address requests and does not announce again: after a
    // restart its address comes from the coordinator's address manager.
    {
        let mut w =
            World::start_extra(false, &["--silent-address-requests", "--announce-once"]).await;
        w.restart().await;
        assert_reachable(&w).await;
    }
    // Only short address to IEEE is known: the device is admitted on the first frame it
    // sends when it wakes up.
    let mut w = World::start_extra(
        false,
        &[
            "--silent-address-requests",
            "--announce-once",
            "--address-manager",
            "nwk-only",
            "--wake-report",
        ],
    )
    .await;
    w.restart().await;
    assert_reachable(&w).await;
}
const SCAN: channel_scan_tests::Spec = channel_scan_tests::Spec {
    source: "znp",
    rssi: false,
    stopped: false,
    duration: 3,
};
#[path = "support/native_channel_scan.rs"]
mod channel_scan_tests;

#[tokio::test]
async fn native_znp_refuses_router_pairing_on_builds_that_need_the_coordinator_window() {
    let w = World::start(false).await;
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["capabilities"]["permit_join_via_router"], false);
    let resources = w.get("/api/v1/resources").await;
    let router = resources["items"][0]["id"].as_str().unwrap();
    let body = request(
        "network",
        NETWORK,
        "network.permit_join",
        json!({"seconds":60,"via":router}),
    );
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 422);
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["code"], "unsupported_action");
    // The whole network still opens on these builds.
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    assert_eq!(open["result"]["scope"], "network");
}

/// A support recording on a native backend keeps the ZCL frames exchanged with the device:
/// a read and its response, and the discovery requests the fixture refuses.
#[tokio::test]
async fn native_znp_support_recording_keeps_the_device_frames() {
    let w = World::start(false).await;
    let data = w.get("/api/v1/resources").await;
    let resource = &data["items"][0];
    let id = resource["id"].as_str().unwrap();
    let started = w
        .execute("resource", id, "device.support.start", json!({}))
        .await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let output = component(resource, "output");
    assert_eq!(
        w.execute("component", output, "device.read", json!({}))
            .await["status"],
        "succeeded"
    );
    let mut body = request("resource", id, "device.support.discover", json!({}));
    body["timeout_ms"] = json!(60000);
    let accepted = w.submit(&body).await;
    let discovered = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(discovered["status"], "succeeded", "{discovered}");
    // The fixture refuses discovery with a Default Response, so no cluster answers it.
    for cluster in discovered["result"]["clusters"].as_array().unwrap() {
        assert_eq!(cluster["status"], "unsupported", "{cluster}");
    }
    let recording = w.get(&format!("/api/v1/resources/{id}/support")).await;
    let frames = recording["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] == "frame")
        .collect::<Vec<_>>();
    let has = |direction: &str, command: u64| {
        frames
            .iter()
            .any(|f| f["direction"] == direction && f["frame_type"] == 0 && f["command"] == command)
    };
    // Read Attributes and its response; Discover Attributes Extended and the refusal.
    assert!(has("out", 0x00) && has("in", 0x01), "{recording}");
    assert!(has("out", 0x15) && has("in", 0x0b), "{recording}");
    // Z-Stack names no application profile for incoming frames.
    assert!(
        frames
            .iter()
            .filter(|f| f["direction"] == "in")
            .all(|f| f["profile"].is_null()),
        "{recording}"
    );
    assert!(frames.iter().all(|f| f["redacted"] == false), "{recording}");
}

#[path = "support/zigbee4_trust_center.rs"]
mod zigbee4_trust_center_tests;

const TOUCHLINK: touchlink_tests::Spec = touchlink_tests::Spec {
    restored: "restore",
    unavailable: Some(&["--touchlink-mode", "no-interpan"]),
    receive: None,
};
#[path = "support/native_touchlink.rs"]
mod touchlink_tests;

const TAKEOVER: takeover_tests::Spec = takeover_tests::Spec {
    emulator: env!("CARGO_BIN_EXE_zeesm-znp-emulator"),
    backend: "znp",
    config: "",
    occupied: &["--formation", "occupied"],
    blank: &["--formation", "blank"],
    other: &["--formation", "occupied", "--ieee", "00124b00000000ff"],
    // The emulator's formation model keeps no backup store, so Stop saves no snapshot.
    checkpoints: false,
};
/// The delivery status the coordinator reports for the unacknowledged reply of the report flood.
/// AF_DATA_CONFIRM reports the device's missing acknowledgement.
const FLOOD_DELIVERY_STATUS: Option<&str> = Some("MAC_NO_ACK (0xe9)");
#[path = "support/native_reply_flood.rs"]
mod reply_flood_tests;
#[path = "support/native_takeover.rs"]
mod takeover_tests;
