// ESPZB device management and lifecycle against the pinned independent simulator: explicit
// interviews, groups, reporting, the reception of each frame, a device that leaves and joins
// again, a device that leaves to rejoin, and the serial and TLS transports.
use super::*;

async fn component_with(device: &Value, capability: &str) -> String {
    device["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|cap| cap["id"] == capability)
        })
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}
async fn device(w: &World, ieee: &str) -> Value {
    w.get("resources").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["external_ids"]["ieee"] == ieee)
        .cloned()
        .unwrap()
}
/// Run an action that needs a revision: the one of `revision_of` (a `resources/{id}` path).
async fn current(
    w: &World,
    (kind, id): (&str, &str),
    revision_of: &str,
    action: &str,
    arguments: Value,
) -> Value {
    let revision = w.get(revision_of).await["revision"].clone();
    let body = json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),
        "target":{"kind":kind,"id":id},"action":action,"arguments":arguments,"timeout_ms":20000,"expected_revision":revision});
    let r = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 202, "{}", r.text().await.unwrap());
    let receipt: Value = r.json().await.unwrap();
    for _ in 0..400 {
        let op = w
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
    panic!("ESPZB operation timeout");
}
/// Wait until `check` holds for the device's record, for at most about 30 seconds: the
/// simulator, a Node process, answers more slowly while many tests run at once.
async fn until(w: &World, ieee: &str, what: &str, check: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..600 {
        let d = device(w, ieee).await;
        if check(&d) {
            return d;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("ESPZB device never {what}: {}", device(w, ieee).await);
}
const PLUG: &str = "0x00124b0022aabb01";
const SENSOR: &str = "0x00124b0022aabb02";

#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_manages_devices_and_follows_leaves_and_rejoins() {
    let w = World::start().await;
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":120}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    w.devices().await;
    let plug = device(&w, PLUG).await;
    let plug_id = plug["id"].as_str().unwrap().to_owned();
    let switch = component_with(&plug, "zeesm.switch").await;
    // Reception: the NCP reports RSSI-derived link quality and the RSSI with each frame.
    let op = w
        .execute("component", &switch, "switch.set", json!({"on":true}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let signal = w.get(&format!("resources/{plug_id}/signal")).await;
    let rssi = signal["rssi"].as_i64().unwrap();
    assert!((-127..0).contains(&rssi), "{signal}");
    assert!(signal["lqi"].as_u64().is_some_and(|l| l <= 255), "{signal}");
    assert_ne!(signal["quality"], "unknown", "{signal}");
    assert_eq!(
        signal["reported_by_backend"],
        json!({"lqi":true,"rssi":true})
    );
    // An explicit interview keeps the device and its components.
    let interview = current(
        &w,
        ("resource", &plug_id),
        &format!("resources/{plug_id}"),
        "device.interview",
        json!({}),
    )
    .await;
    assert_eq!(interview["status"], "succeeded", "{interview}");
    assert_eq!(device(&w, PLUG).await["components"], plug["components"]);
    // A group with the plug: membership readback and a group command.
    let group = w
        .execute(
            "network",
            NETWORK,
            "group.create",
            json!({"name":"Plugs","members":[switch]}),
        )
        .await;
    assert_eq!(group["status"], "succeeded", "{group}");
    let groups = w.get("groups").await;
    let created = groups["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["name"] == "Plugs")
        .unwrap()
        .clone();
    assert_eq!(created["members"], json!([switch]), "{created}");
    let off = w
        .execute(
            "group",
            created["id"].as_str().unwrap(),
            "group.switch.set",
            json!({"on":false}),
        )
        .await;
    assert_eq!(off["status"], "succeeded", "{off}");
    // Reporting on the sensor, read back from the device.
    let sensor = device(&w, SENSOR).await;
    let temperature = sensor["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "temperature")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let reporting = current(
        &w,
        ("component", &temperature),
        &format!("resources/{}", sensor["id"].as_str().unwrap()),
        "reporting.configure",
        json!({"property":"temperature","minimum_interval_s":10,"maximum_interval_s":600,"change_raw":50}),
    )
    .await;
    assert_eq!(reporting["status"], "succeeded", "{reporting}");
    // The sensor is told to leave without rejoining: the NCP's leave notification marks it
    // as left, and it is unavailable until it joins again.
    let sensor_id = sensor["id"].as_str().unwrap().to_owned();
    let leave = current(
        &w,
        ("resource", &sensor_id),
        &format!("resources/{sensor_id}"),
        "device.leave",
        json!({}),
    )
    .await;
    assert_eq!(leave["status"], "succeeded", "{leave}");
    let left = until(&w, SENSOR, "left", |d| !d["left_at"].is_null()).await;
    assert_eq!(left["availability"], "unavailable", "{left}");
    // It joins again while pairing is open: its join interview brings back the same record.
    w.join("sensor").await;
    let back = until(&w, SENSOR, "returned", |d| {
        d["left_at"].is_null() && d["availability"] == "online"
    })
    .await;
    assert_eq!(back["id"], sensor["id"]);
    assert_eq!(back["name"], sensor["name"]);
    // The plug leaves to rejoin: no leave is recorded, it comes back at its address and the
    // gateway records how.
    w.ctl("/devices/plug/leave", json!({"rejoin":true})).await;
    let mut signal = Value::Null;
    for _ in 0..200 {
        signal = w.get(&format!("resources/{plug_id}/signal")).await;
        if !signal["last_rejoin"].is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(signal["last_rejoin"]["kind"], "announce", "{signal}");
    let plug = device(&w, PLUG).await;
    assert_eq!(
        (plug["left_at"].clone(), plug["availability"].clone()),
        (Value::Null, json!("online")),
        "{plug}"
    );
    let op = w
        .execute("component", &switch, "switch.set", json!({"on":true}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
}

struct Task(tokio::task::JoinHandle<()>);
impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}
async fn switch_once(w: &World) {
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    w.devices().await;
    let plug = device(w, PLUG).await;
    let switch = component_with(&plug, "zeesm.switch").await;
    let op = w
        .execute("component", &switch, "switch.set", json!({"on":true}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_serial_transport_runs_through_a_pseudo_terminal_and_holds_its_lease() {
    use tokio_serial::SerialPort;
    let mut w = World::start().await;
    w.daemon.take();
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    let target = config.networks[0]
        .transport
        .strip_prefix("tcp:")
        .unwrap()
        .to_owned();
    let (mut master, mut slave) = tokio_serial::SerialStream::pair().unwrap();
    slave.set_exclusive(false).unwrap();
    // The fixture keeps its end open but releases the advisory lock for the daemon.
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
        baud: 460800,
        flow_control: "none".into(),
    });
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    let second = zeesm::transport::connect(&config.networks[0]).await;
    assert!(second.is_err(), "a second owner must be refused");
    assert!(second.err().unwrap().to_string().contains("already owned"));
    switch_once(&w).await;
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
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_tls_transport_verifies_server_and_client_identity() {
    use rustls::pki_types::pem::PemObject;
    use std::sync::Arc;
    let mut w = World::start().await;
    w.daemon.take();
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    let target = config.networks[0]
        .transport
        .strip_prefix("tcp:")
        .unwrap()
        .to_owned();
    let identity = certificate(w._directory.path(), "trusted");
    let unrelated = certificate(w._directory.path(), "unrelated");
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
                accepted = listener.accept() => {
                    let (stream, _) = accepted.unwrap();
                    let acceptor = acceptor.clone();
                    let target = target.clone();
                    tasks.spawn(async move {
                        if let Ok(Ok(mut tls)) = tokio::time::timeout(Duration::from_secs(3), acceptor.accept(stream)).await {
                            let mut tcp = tokio::net::TcpStream::connect(target).await.unwrap();
                            let _ = tokio::io::copy_bidirectional(&mut tls, &mut tcp).await;
                        }
                    });
                },
                _ = tasks.join_next(), if !tasks.is_empty() => {},
            }
        }
    }));
    config.networks[0].transport = format!("tls:{address}");
    config.networks[0].tls = Some(zeesm::config::ClientTls {
        server_name: "coordinator.test".into(),
        ca_file: identity.certificate_file.clone(),
        client_identity: Some(identity),
    });
    // A wrong server name or an unrelated CA never connects.
    let mut wrong_name = config.networks[0].clone();
    wrong_name.tls.as_mut().unwrap().server_name = "incorrect.test".into();
    assert!(zeesm::transport::connect(&wrong_name).await.is_err());
    let mut wrong_ca = config.networks[0].clone();
    wrong_ca.tls.as_mut().unwrap().ca_file = unrelated.certificate_file;
    assert!(zeesm::transport::connect(&wrong_ca).await.is_err());
    // Without a client identity the server ends the handshake: nothing reaches the NCP.
    let mut no_identity = config.networks[0].clone();
    no_identity.tls.as_mut().unwrap().client_identity = None;
    if let Ok(mut stream) = zeesm::transport::connect(&no_identity).await {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let _ = stream.write_all(&[0xc0, 0xc0]).await;
        let mut buffer = [0u8; 16];
        let read = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buffer)).await;
        assert!(
            !matches!(read, Ok(Ok(n)) if n > 0),
            "an unauthenticated client must not get answers"
        );
    }
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    switch_once(&w).await;
}
