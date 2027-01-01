use super::*;
use rustls::pki_types::pem::PemObject;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn listing(w: &World, token: &str) -> reqwest::RequestBuilder {
    w.client
        .post(format!("{}/mcp", w.url))
        .bearer_auth(token)
        .header("accept", "application/json, text/event-stream")
        .header("Mcp-Protocol-Version", "2026-07-28")
        .header("Mcp-Method", "tools/list")
        .json(&message("2026-07-28", "tools/list", json!({})))
}

async fn response_headers(socket: &mut (impl tokio::io::AsyncRead + Unpin)) -> Vec<u8> {
    tokio::time::timeout(Wait::from_secs(4), async {
        let mut headers = Vec::new();
        while !headers.ends_with(b"\r\n\r\n") {
            headers.push(socket.read_u8().await.unwrap());
            assert!(headers.len() < 8192);
        }
        headers
    })
    .await
    .expect("HTTP headers did not arrive")
}

async fn partial(w: &World, token: &str) -> tokio::net::TcpStream {
    let host = w.url.trim_start_matches("http://");
    let mut socket = tokio::net::TcpStream::connect(host).await.unwrap();
    // Hyper sends Continue only once the authenticated handler polls the body,
    // after acquiring request and byte ownership. This avoids a timing guess.
    socket.write_all(format!("POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMcp-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/list\r\nContent-Length: 4096\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let headers = response_headers(&mut socket).await;
    assert!(headers.starts_with(b"HTTP/1.1 100"), "{headers:?}");
    socket.write_all(b"{").await.unwrap();
    socket
}

#[tokio::test]
async fn mcp_http_partial_bodies_bound_ownership_leave_control_and_release_on_disconnect() {
    // One running network is one 4 MiB outbound unit; each request reserves 1 MiB. Four
    // running networks grow it to 16 (`sizing` tests).
    let limit = 4;
    let w = World::start(false).await;
    let (_, component) = w.component().await;
    let issuer = Issuer::start().await;
    enable(&w, &issuer, vec![]).await;
    let token = issuer.token(&w, "read");
    let mut held = Vec::new();
    for _ in 0..limit {
        held.push(partial(&w, &token).await);
    }
    let response = listing(&w, &token).send().await.unwrap();
    assert_eq!(response.status(), 429);
    assert_eq!(
        response.json::<Value>().await.unwrap()["code"],
        "resource_limit"
    );
    assert_eq!(
        execute(&w, "component", &component, "switch.toggle", json!({})).await["status"],
        "succeeded"
    );
    held.clear();
    let mut recovered = false;
    for _ in 0..30 {
        let response = listing(&w, &token).send().await.unwrap();
        if response.status() == 200 {
            recovered = true;
            break;
        }
        assert_eq!(response.status(), 429);
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert!(recovered, "disconnected bodies retained their reservations");
    // A second full set proves recovery of every reservation, not one slot.
    for _ in 0..limit {
        held.push(partial(&w, &token).await);
    }
    assert_eq!(listing(&w, &token).send().await.unwrap().status(), 429);
    drop(held);
    assert_eq!(issuer.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mcp_http_stalled_body_deadline_releases_ownership_without_admitting_commands() {
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    enable(&w, &issuer, vec![]).await;
    let token = issuer.token(&w, "read");
    let mut socket = partial(&w, &token).await;
    let started = std::time::Instant::now();
    let mut response = Vec::new();
    tokio::time::timeout(Wait::from_secs(13), socket.read_to_end(&mut response))
        .await
        .expect("stalled body exceeded its deadline")
        .unwrap();
    assert!(response.starts_with(b"HTTP/1.1 408"), "{response:?}");
    assert!(started.elapsed() >= Wait::from_secs(9));
    let mut held = Vec::new();
    for _ in 0..4 {
        held.push(partial(&w, &token).await);
    }
    assert_eq!(listing(&w, &token).send().await.unwrap().status(), 429);
    drop(held);
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        0
    );
}

#[tokio::test]
async fn mcp_http_slow_issuer_has_one_fetch_failure_backoff_and_no_bearer_forwarding() {
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    issuer.delay_ms.store(10_000, Ordering::SeqCst);
    enable(&w, &issuer, vec![]).await;
    let token = issuer.token(&w, "read");
    let request = listing(&w, &token);
    let waiting = tokio::spawn(async move { request.send().await.unwrap() });
    tokio::time::timeout(Wait::from_secs(3), async {
        while issuer.hits.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Wait::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    for _ in 0..8 {
        let response = tokio::time::timeout(Wait::from_secs(2), listing(&w, &token).send())
            .await
            .expect("request queued behind a signing-key refresh")
            .unwrap();
        assert_eq!(response.status(), 503);
    }
    let (_, component) = w.component().await;
    assert_eq!(
        execute(&w, "component", &component, "switch.toggle", json!({})).await["status"],
        "succeeded"
    );
    assert_eq!(
        tokio::time::timeout(Wait::from_secs(6), waiting)
            .await
            .unwrap()
            .unwrap()
            .status(),
        503
    );
    assert_eq!(issuer.hits.load(Ordering::SeqCst), 1);
    issuer.delay_ms.store(0, Ordering::SeqCst);
    assert_eq!(listing(&w, &token).send().await.unwrap().status(), 503);
    assert_eq!(
        issuer.hits.load(Ordering::SeqCst),
        1,
        "timeout consumed the failure backoff"
    );
    tokio::time::sleep(Wait::from_millis(5100)).await;
    assert_eq!(listing(&w, &token).send().await.unwrap().status(), 200);
    assert_eq!(issuer.hits.load(Ordering::SeqCst), 2);
    assert_eq!(issuer.bearer_leaks.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn mcp_http_issuer_redirects_are_not_followed_and_rate_overload_recovers() {
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    issuer.status.store(302, Ordering::SeqCst);
    enable(&w, &issuer, vec![]).await;
    let token = issuer.token(&w, "read");
    assert_eq!(listing(&w, &token).send().await.unwrap().status(), 503);
    assert_eq!(
        issuer.hits.load(Ordering::SeqCst),
        1,
        "JWKS redirect was followed"
    );
    issuer.status.store(200, Ordering::SeqCst);
    enable(&w, &issuer, vec![]).await;
    assert_eq!(listing(&w, &token).send().await.unwrap().status(), 200);
    let mut limited = false;
    for _ in 0..150 {
        let response = listing(&w, &token).send().await.unwrap();
        if response.status() == 429 {
            limited = true;
            assert_eq!(
                response.json::<Value>().await.unwrap()["code"],
                "resource_limit"
            );
            break;
        }
        assert_eq!(response.status(), 200);
        response.bytes().await.unwrap();
    }
    assert!(
        limited,
        "verification and principal rate limits were bypassed"
    );
    assert_eq!(issuer.hits.load(Ordering::SeqCst), 2);
    let (_, component) = w.component().await;
    assert_eq!(
        execute(&w, "component", &component, "switch.toggle", json!({})).await["status"],
        "succeeded"
    );
    tokio::time::sleep(Wait::from_millis(200)).await;
    assert_eq!(listing(&w, &token).send().await.unwrap().status(), 200);
    assert_eq!(issuer.bearer_leaks.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn mcp_http_replacing_all_subjects_reclaims_idle_rate_entries_without_restart() {
    use super::super::configuration_apply_tests::*;
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    let mut config = enable(&w, &issuer, vec![]).await;
    let template = config.mcp.principals[0].clone();
    config.mcp.principals = (0..64)
        .map(|i| {
            let mut grant = template.clone();
            grant.subject = format!("original-{i}");
            grant
        })
        .collect();
    let current = w.get("/api/v1/configuration").await;
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    for i in 0..64 {
        let mut claims = issuer.claims(&w, "read");
        claims["sub"] = json!(format!("original-{i}"));
        let token = signed(
            &issuer.key,
            json!({"alg":"EdDSA","kid":"one","typ":"at+jwt"}),
            claims,
        );
        assert_eq!(listing(&w, &token).send().await.unwrap().status(), 200);
        tokio::time::sleep(Wait::from_millis(55)).await;
    }
    // All 65 rate entries, including the administrator, have been used. Current
    // enrollment replaces them; a historical identity cannot hold a slot forever.
    enable(&w, &issuer, vec![]).await;
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    assert_eq!(
        listing(&w, &issuer.token(&w, "read"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let mut claims = issuer.claims(&w, "read");
    claims["sub"] = json!("original-0");
    let old = signed(
        &issuer.key,
        json!({"alg":"EdDSA","kid":"one","typ":"at+jwt"}),
        claims,
    );
    assert_eq!(listing(&w, &old).send().await.unwrap().status(), 401);
}

#[tokio::test]
async fn mcp_http_chunked_overflow_and_token_expiry_during_body_do_not_actuate() {
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    enable(&w, &issuer, vec![]).await;
    let host = w.url.trim_start_matches("http://");
    let token = issuer.token(&w, "read control");
    let mut socket = tokio::net::TcpStream::connect(host).await.unwrap();
    socket.write_all(format!("POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let chunk = format!("4000\r\n{}\r\n", " ".repeat(16 * 1024));
    for _ in 0..17 {
        if socket.write_all(chunk.as_bytes()).await.is_err() {
            break;
        }
    }
    let _ = socket.write_all(b"0\r\n\r\n").await;
    let mut response = Vec::new();
    let read = tokio::time::timeout(Wait::from_secs(5), socket.read_to_end(&mut response))
        .await
        .unwrap();
    if let Err(error) = read {
        assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset);
    }
    assert!(response.starts_with(b"HTTP/1.1 413"), "{response:?}");
    let (_, component) = w.component().await;
    let body = message("2026-07-28", "tools/call", json!({"name":"execute","arguments":{"request":request("component", &component, "switch.toggle", json!({}))}})).to_string();
    let mut claims = issuer.claims(&w, "read control");
    claims["exp"] = json!(Utc::now().timestamp() + 2);
    let short = signed(
        &issuer.key,
        json!({"alg":"EdDSA","kid":"one","typ":"at+jwt"}),
        claims,
    );
    let mut socket = tokio::net::TcpStream::connect(host).await.unwrap();
    socket.write_all(format!("POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {short}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMcp-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/call\r\nMcp-Name: execute\r\nExpect: 100-continue\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).as_bytes()).await.unwrap();
    assert!(
        response_headers(&mut socket)
            .await
            .starts_with(b"HTTP/1.1 100")
    );
    tokio::time::sleep(Wait::from_millis(2200)).await;
    socket.write_all(body.as_bytes()).await.unwrap();
    let mut response = String::new();
    tokio::time::timeout(Wait::from_secs(5), socket.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("\"isError\":true"), "{response}");
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        0
    );
    assert_eq!(listing(&w, &token).send().await.unwrap().status(), 200);
}

#[cfg(target_os = "linux")]
async fn tls(w: &mut World) -> rustls::ClientConfig {
    use super::super::configuration_apply_tests::*;
    use std::os::unix::fs::PermissionsExt;
    let certificate = w.dir.path().join("mcp-server.pem");
    let key = w.dir.path().join("mcp-server.key");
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
                "/CN=localhost",
                "-addext",
                "subjectAltName=DNS:localhost,IP:127.0.0.1",
                "-addext",
                "basicConstraints=critical,CA:FALSE",
                "-addext",
                "extendedKeyUsage=serverAuth",
                "-keyout",
            ])
            .arg(&key)
            .arg("-out")
            .arg(&certificate)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    );
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    let pem = std::fs::read(&certificate).unwrap();
    let (current, mut config) = candidate(w).await;
    config.api.tls = Some(zeesm::config::Tls {
        certificate_file: certificate,
        private_key_file: key,
    });
    let receipt = accepted(w, &application(&config, &current["revision"])).await;
    w.url = w.url.replace("http://", "https://");
    w.client = Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(&pem).unwrap())
        .build()
        .unwrap();
    assert_eq!(
        outcome(w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    let mut roots = rustls::RootCertStore::empty();
    for certificate in rustls::pki_types::CertificateDer::pem_slice_iter(&pem) {
        roots.add(certificate.unwrap()).unwrap();
    }
    rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn mcp_http_stalled_reader_is_disconnected_and_control_remains_available() {
    for encrypted in [false, true] {
        stalled_reader(encrypted).await;
    }
}

#[cfg(target_os = "linux")]
async fn stalled_reader(encrypted: bool) {
    trait Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin {}
    impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin> Io for T {}
    let mut w = World::start_fixture(false, 0, 100).await;
    let tls = if encrypted {
        Some(tls(&mut w).await)
    } else {
        None
    };
    let issuer = Issuer::start().await;
    enable(&w, &issuer, vec![]).await;
    let token = issuer.token(&w, "read");
    let value = tool(
        &w,
        &token,
        "2026-07-28",
        "list_devices",
        json!({"limit":100}),
    )
    .await;
    assert!(value["result"]["structuredContent"]["next_cursor"].is_null());
    assert_eq!(
        value["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .len(),
        100
    );
    assert!(serde_json::to_vec(&value).unwrap().len() > 150_000);
    let (_, component) = w.component().await;
    let host = w.url.split("://").nth(1).unwrap();
    let client = tokio::net::TcpSocket::new_v4().unwrap();
    // A small receive buffer makes the responses back up into the server's socket once the client
    // stops reading after the headers. A TLS client decrypts nothing until a whole record (up to
    // 16 KiB) has arrived, so its buffer holds one record: through a 1 KiB buffer, loopback TCP on
    // Linux 6.18 delivered about 2 KB/s, slower than the server's 5 s write-stall limit allows.
    client
        .set_recv_buffer_size(if encrypted { 64 * 1024 } else { 1024 })
        .unwrap();
    let socket = client.connect(host.parse().unwrap()).await.unwrap();
    let server_port = socket.peer_addr().unwrap().port();
    let client_port = socket.local_addr().unwrap().port();
    let mut socket: Box<dyn Io> = match tls {
        Some(config) => Box::new(
            tokio_rustls::TlsConnector::from(Arc::new(config))
                .connect(
                    rustls::pki_types::ServerName::try_from("localhost").unwrap(),
                    socket,
                )
                .await
                .unwrap(),
        ),
        None => Box::new(socket),
    };
    let body = message(
        "2026-07-28",
        "tools/call",
        json!({"name":"list_devices","arguments":{"limit":100}}),
    )
    .to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMcp-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/call\r\nMcp-Name: list_devices\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    // Keep complete requests queued, so header-idle timeout cannot masquerade
    // as a write deadline. The receive window closes while responses accumulate.
    for _ in 0..40 {
        socket.write_all(request.as_bytes()).await.unwrap();
    }
    let connected = || {
        let local = format!("0100007F:{server_port:04X}");
        let remote = format!("0100007F:{client_port:04X}");
        std::fs::read_to_string("/proc/net/tcp")
            .unwrap()
            .lines()
            .any(|line| {
                let fields: Vec<_> = line.split_whitespace().collect();
                fields.get(1) == Some(&local.as_str())
                    && fields.get(2) == Some(&remote.as_str())
                    && fields.get(3) == Some(&"01")
            })
    };
    assert!(connected());
    let headers = response_headers(&mut socket).await;
    assert!(headers.starts_with(b"HTTP/1.1 200"));
    tokio::time::timeout(Wait::from_secs(9), async {
        while connected() {
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
    })
    .await
    .expect("MCP retained a stalled writer after the response deadline");
    drop(socket);
    assert_eq!(listing(&w, &token).send().await.unwrap().status(), 200);
    assert_eq!(
        execute(&w, "component", &component, "switch.toggle", json!({})).await["status"],
        "succeeded"
    );
}
